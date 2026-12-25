use std::future::pending;
use std::sync::Arc;
use std::time::{Duration, Instant};

use caudra_config::config_file::load_global_config;
use caudra_config::limits::{ModelUse, Refusal as SpaceRefusal};
use caudra_config::providers::ProvidersConfig;
use caudra_config::spaces::SpaceContext;
use caudra_config::{ModelPolicy, global_config_path};
use caudra_storage::StateDir;
use caudra_storage::id::{CallId, NodeId, RequestId};
use caudra_storage::spaces::ItemKind;
use caudra_storage::usage_ledger::inference::{
    Admission, Amounts, Attempt, InferenceError, Limits, Machine, Outcome, Reservation, Usage,
};
use caudra_storage::usage_ledger::{LedgerPurpose, UsageLedger};
use flume::{Receiver, Sender};
use futures_lite::future::{or, zip};
use serde::Serialize;
use serde_json::Value;
use smol::{Timer, unblock};
use url::{Host, Url};

use super::{Call, Encoder, Event, Failure, Refusal, Request, Selected};
use crate::model_data::current;
use crate::provider::{Provider, ProviderKind, built_in_specs};
use crate::provider_accounts::registry::{check_account, local_accounts, pinned_local_account};
use crate::provider_accounts::{RoutedProviderAccount, SelectionMode};
use crate::providers::anthropic::shared::{LONG_CONTEXT_WINDOW, strip_long_context};
use crate::providers::anthropic::{Anthropic, bedrock};
use crate::providers::openai::responses::RESPONSES_PATH;
use crate::providers::openai_compat::CHAT_COMPLETIONS_PATH;
use crate::providers::{Timeouts, custom};
use crate::spending::price;
use crate::timing::timed;
use crate::{
    AgentError, Billing, Message, Model, ModelPricing, ProviderEvent, RequestOptions,
    StreamResponse, ThinkingConfig,
};

/// The output limit a choice suggests, where the model allows that much.
const SUGGESTED_OUTPUT: u32 = 16_384;
const FIRST_ATTEMPT: u32 = 1;
const PROVIDER_QUEUE: usize = 8;
const PROVIDER_TIMEOUT: Duration = Duration::from_secs(600);
const DELIVERY_TIMEOUT: Duration = Duration::from_secs(5);
const MICROS_PER_USD: f64 = 1_000_000.0;
/// More than a provider adds to a request before it counts the tokens.
const INPUT_OVERHEAD: u64 = 4096;
/// More than any provider bills for one image, however few bytes it takes.
const IMAGE_TOKENS: u64 = 8192;
const MESSAGES_PATH: &str = "/v1/messages";
const UNSUPPORTED: Failure = Failure::Refused {
    reason: Refusal::Unsupported,
};
const DENIED: Failure = Failure::Refused {
    reason: Refusal::Denied,
};
const INTERNAL: Failure = Failure::Refused {
    reason: Refusal::Internal,
};

#[derive(Clone, Debug, PartialEq, Eq)]
enum Backend {
    Anthropic,
    OpenAiCompatible,
    Local,
}

#[derive(Clone)]
pub struct Route {
    provider: Arc<dyn Provider>,
    model: Model,
    slug: String,
    account: String,
    billing: Billing,
    options: RequestOptions,
    output_cap: u32,
    backend: Backend,
}

/// A model and account a computer may be allowed to use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Choice {
    pub model: String,
    pub account: String,
    pub max_output: u32,
    pub output_cap: u32,
    /// The most one request may use at `output_cap`.
    pub maximum: Amounts,
}

/// Every model and account of this machine whose cost Caudra can limit.
pub fn choices(state: &StateDir) -> Vec<Choice> {
    let data = current();
    let providers = ProvidersConfig::load();
    let anthropic = ProviderKind::Anthropic.to_string();
    let mut specs = built_in_specs(&anthropic);
    specs.extend(custom::declared_model_specs());
    let mut choices = Vec::new();
    for spec in specs {
        let Some((slug, _)) = spec.split_once('/') else {
            continue;
        };
        let Some(max_output) = Model::from_spec(&spec)
            .ok()
            .and_then(|model| model.max_output_tokens)
        else {
            continue;
        };
        let output_cap = max_output.min(SUGGESTED_OUTPUT);
        for (account, _) in local_accounts(state, slug, &providers, &data).unwrap_or_default() {
            let maximum =
                Route::pinned(state, &spec, &account, output_cap).and_then(|route| route.maximum());
            if let Ok(maximum) = maximum {
                choices.push(Choice {
                    model: spec.clone(),
                    account,
                    max_output,
                    output_cap,
                    maximum,
                });
            }
        }
    }
    choices
}

#[derive(Clone)]
pub struct Scope {
    pub state: StateDir,
    pub limits: Limits,
    pub machine: Machine,
    pub guest: NodeId,
    pub parent: CallId,
    pub request: RequestId,
    pub purpose: LedgerPurpose,
}

impl Route {
    pub fn pinned(
        state: &StateDir,
        spec: &str,
        account: &str,
        output_cap: u32,
    ) -> Result<Self, Failure> {
        let config = load_global_config(&global_config_path().ok_or(DENIED)?)
            .map_err(|_| DENIED)?
            .settings
            .provider;
        let policy = ModelPolicy::new(
            &config.allowed_models.unwrap_or_default(),
            &config.excluded_models.unwrap_or_default(),
        )
        .map_err(|_| DENIED)?;
        let (slug, id) = spec.split_once('/').ok_or(UNSUPPORTED)?;
        let data = current();
        let providers = ProvidersConfig::load();
        let backend = if slug == ProviderKind::Anthropic.to_string() && !bedrock::is_enabled() {
            Backend::Anthropic
        } else {
            let def = custom::own_definition(slug, &providers).ok_or(UNSUPPORTED)?;
            if !def.models.iter().any(|m| m.id == id) {
                return Err(UNSUPPORTED);
            }
            let fields = def.model_settings(id);
            if fields.context_window.is_none() || fields.max_output_tokens.is_none() {
                return Err(UNSUPPORTED);
            }
            match custom::base_kind(slug) {
                Some(ProviderKind::OpenAi)
                    if fields.pricing_input == Some(0.0) && fields.pricing_output == Some(0.0) =>
                {
                    Backend::Local
                }
                Some(ProviderKind::OpenAi) => Backend::OpenAiCompatible,
                Some(ProviderKind::Anthropic) => Backend::Anthropic,
                _ => return Err(UNSUPPORTED),
            }
        };
        let mut model = Model::from_spec_with_policy(spec, &policy).map_err(|_| DENIED)?;
        if model.spec() != spec || model.model_revision != data.revision {
            return Err(DENIED);
        }
        let pin = pinned_local_account(state, slug, account, &providers, &data).ok_or(DENIED)?;
        if pin.is_oauth() || backend == Backend::Local && pin.optional_api_key().is_some() {
            return Err(DENIED);
        }
        let provider: Box<dyn Provider> = if slug == ProviderKind::Anthropic.to_string() {
            if model.entry.is_none() || pin.optional_api_key().is_none() {
                return Err(UNSUPPORTED);
            }
            Box::new(Anthropic::new(&pin, Timeouts::default()).map_err(|_| DENIED)?)
        } else {
            custom::create(slug, &pin, Timeouts::default()).map_err(|_| DENIED)?
        };
        model.billing = pin.billing();
        let options = RequestOptions {
            thinking: ThinkingConfig::Off,
            ..RequestOptions::default()
        };
        let mut route = Self {
            provider: timed(slug, provider).into(),
            model,
            slug: slug.to_owned(),
            account: account.to_owned(),
            billing: pin.billing(),
            options,
            output_cap,
            backend,
        };
        route.maximum()?;
        route.model.max_output_tokens = Some(output_cap);
        route.check_wire(&Call {
            messages: vec![Message::user(String::new())],
            system: String::new(),
            tools: Value::Null,
            options: route.options.clamped(&route.model),
        })?;
        Ok(route)
    }

    pub fn selected(&self) -> Selected {
        let model = &self.model;
        Selected {
            spec: model.spec(),
            context_window: model.context_window,
            max_output_tokens: self.output_cap,
            vision: model.supports_vision(),
            tool_examples: model.supports_tool_examples(),
            reasoning: self.provider.reasoning_transport(model),
        }
    }

    /// The most a request that fills the model's window may use.
    pub fn maximum(&self) -> Result<Amounts, Failure> {
        self.amounts(u64::from(self.model.context_window))
    }

    /// The most input the provider may bill for a request of `bytes` with `images`. A token takes
    /// at least one byte. A window that is only the prompt budget Caudra keeps to does not stop a
    /// computer from sending more.
    fn input_bound(&self, bytes: u64, images: u64) -> u64 {
        let model = &self.model;
        let budget = model.window_excludes_output
            || model
                .entry
                .as_ref()
                .is_some_and(|entry| entry.window_excludes_output);
        let accepted = if budget {
            model.context_window.max(LONG_CONTEXT_WINDOW)
        } else {
            model.context_window
        };
        (bytes + INPUT_OVERHEAD + images * IMAGE_TOKENS).min(accepted.into())
    }

    fn amounts(&self, input: u64) -> Result<Amounts, Failure> {
        let model = &self.model;
        if self.slug != model.provider.as_ref()
            || self.billing != model.billing
            || self.options.cross.is_some()
            || self.options.fast
            || self.output_cap == 0
            || model
                .max_output_tokens
                .is_none_or(|cap| cap < self.output_cap)
            || model.context_window == 0
            || model.dated_rates.is_some()
            || model.manifest.is_some_and(|m| m.pricing_schedule.is_some())
            || (self.backend == Backend::Anthropic && self.billing.is_subscription())
        {
            return Err(UNSUPPORTED);
        }
        let output = u64::from(self.output_cap);
        let cost_micros = if self.backend == Backend::Local {
            if model.pricing != ModelPricing::ZERO || self.billing.is_subscription() {
                return Err(UNSUPPORTED);
            }
            1
        } else {
            let pricing = &model.pricing;
            let mut max_input = 0.0_f64;
            let mut max_output = 0.0_f64;
            let mut include = |read: f64, write: f64, fresh: f64, generated: f64| {
                if [read, write, fresh, generated]
                    .iter()
                    .any(|r| !r.is_finite() || *r < 0.0)
                    || fresh == 0.0
                    || generated == 0.0
                    || read == 0.0
                    || (write == 0.0 && self.backend == Backend::Anthropic)
                {
                    return Err(UNSUPPORTED);
                }
                max_input = max_input.max(fresh).max(read).max(write);
                max_output = max_output.max(generated);
                Ok(())
            };
            include(
                pricing.cache_read,
                pricing.cache_write,
                pricing.input,
                pricing.output,
            )?;
            for tier in pricing.tiers.iter() {
                include(tier.cache_read, tier.cache_write, tier.input, tier.output)?;
            }
            input
                .checked_mul(max_input.ceil() as u64)
                .and_then(|i| i.checked_add(output.checked_mul(max_output.ceil() as u64)?))
                .filter(|&cost| cost <= i64::MAX as u64)
                .ok_or(UNSUPPORTED)?
        };
        Ok(Amounts {
            tokens: input + output,
            cost_micros,
        })
    }

    /// Whether `space` lets a request use the route's model and account now.
    pub fn check(&self, space: &SpaceContext) -> Result<(), SpaceRefusal> {
        let view = space.check_request(ModelUse::Chat, &self.model.spec(), price(&self.model))?;
        check_account(view.limits(), &self.slug, &self.account, None)?;
        Ok(())
    }

    /// Refuses a request whose cost has no limit, and returns how many bytes it sends.
    fn check_wire(&self, call: &Call) -> Result<u64, Failure> {
        let wire = self
            .provider
            .wire_request(
                &self.model,
                &call.messages,
                &call.system,
                &call.tools,
                &call.options,
                None,
            )
            .map_err(|error| Failure::from(&error))?;
        let url = Url::parse(&wire.url).map_err(|_| UNSUPPORTED)?;
        let loopback = match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            _ => false,
        };
        if !matches!(url.scheme(), "http" | "https")
            || !loopback && (self.backend == Backend::Local || url.scheme() != "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
        {
            return Err(UNSUPPORTED);
        }
        let body = &wire.body;
        let (id, cap) = match self.backend {
            Backend::Anthropic if !url.path().ends_with(MESSAGES_PATH) || url.query().is_some() => {
                return Err(UNSUPPORTED);
            }
            Backend::Anthropic => (strip_long_context(&self.model.id), "max_tokens"),
            _ if url.path().ends_with(RESPONSES_PATH) => {
                (self.model.id.as_str(), "max_output_tokens")
            }
            _ if url.path().ends_with(CHAT_COMPLETIONS_PATH)
                && body["stream_options"]["include_usage"] == true =>
            {
                (self.model.id.as_str(), "max_tokens")
            }
            _ => return Err(UNSUPPORTED),
        };
        if wire.method != "POST"
            || body["model"] != id
            || body["stream"] != true
            || body[cap] != self.output_cap
            || ["speed", "service_tier", "best_of", "n"]
                .iter()
                .any(|key| body.get(key).is_some())
        {
            return Err(UNSUPPORTED);
        }
        let bytes = serde_json::to_vec(body).map_err(|_| INTERNAL)?.len();
        Ok(bytes as u64)
    }

    fn reserve(
        &mut self,
        scope: &Scope,
        request: Request,
    ) -> Result<(Call, Attempt, u64), Failure> {
        let computer = scope.machine.computer.to_string();
        let space = SpaceContext::enter_home(&scope.state, ItemKind::Computer, &computer)
            .map_err(|_| DENIED)?;
        self.check(&space).map_err(|_| DENIED)?;
        self.maximum()?;
        let images = request.image_count() as u64;
        self.model.max_output_tokens = Some(self.output_cap);
        let purpose = scope.purpose.storage_name();
        let mut call = request
            .into_call(&self.model, purpose)
            .map_err(|e| Failure::from(&e))?;
        call.options = self.options.clamped(&self.model);
        call.options.purpose = Some(purpose);
        call.options.space = Some(space);
        let input = self.input_bound(self.check_wire(&call)?, images);
        let reservation = Reservation {
            id: Attempt {
                machine: scope.machine.clone(),
                request: scope.request,
                number: FIRST_ATTEMPT,
            },
            guest: scope.guest,
            parent: scope.parent,
            provider: self.slug.clone(),
            account: self.account.clone(),
            model: self.model.id.clone(),
            effort: call.options.thinking.label_for(&self.model),
            purpose: scope.purpose,
            subscription: self.billing.is_subscription(),
            maximum: self.amounts(input)?,
        };
        let mut ledger = UsageLedger::open(&scope.state).map_err(|_| INTERNAL)?;
        match ledger.reserve_inference(&reservation, &scope.limits) {
            Ok(Admission::Dispatch) => Ok((call, reservation.id, input)),
            Err(InferenceError::Storage(_)) => Err(INTERNAL),
            Ok(Admission::Existing) | Err(_) => Err(DENIED),
        }
    }

    fn matches(&self, account: &RoutedProviderAccount) -> bool {
        account.provider == self.slug
            && account.name == self.account
            && account.billing == self.billing
            && account.mode == SelectionMode::Pinned
    }

    fn usage(&self, response: &StreamResponse, elapsed: Duration) -> Option<Usage> {
        let counts = &response.usage;
        if response
            .provider_account
            .as_ref()
            .is_some_and(|account| !self.matches(account))
            || counts.total_input() == 0
            || counts.reasoning > counts.output
            || (counts.output == 0 && !response.message.content.is_empty())
        {
            return None;
        }
        let cost_micros = if self.backend == Backend::Local {
            0
        } else {
            let pricing = &self.model.pricing;
            if counts.cache_creation != 0
                && (pricing.cache_write == 0.0
                    || pricing.tiers.iter().any(|tier| tier.cache_write == 0.0))
            {
                return None;
            }
            let micros = (self.model.billed_cost(counts, false)? * MICROS_PER_USD).ceil();
            if !(0.0..i64::MAX as f64).contains(&micros) {
                return None;
            }
            micros as u64
        };
        Some(Usage {
            input: counts.input.try_into().ok()?,
            cache_read: counts.cache_read.try_into().ok()?,
            cache_creation: counts.cache_creation.try_into().ok()?,
            output: counts.output.try_into().ok()?,
            reasoning: counts.reasoning.try_into().ok()?,
            duration_ms: elapsed.as_millis().try_into().ok()?,
            cost_micros,
        })
    }
}

async fn send(events: &Sender<Event>, event: Event) -> bool {
    or(async { events.send_async(event).await.is_ok() }, async {
        Timer::after(DELIVERY_TIMEOUT).await;
        false
    })
    .await
}

async fn run(
    mut route: Route,
    scope: Scope,
    request: Request,
    events: &Sender<Event>,
    cancel: Receiver<()>,
) -> Result<Event, Failure> {
    if events.capacity().is_none() {
        return Err(DENIED);
    }
    if events.is_disconnected() || cancel.try_recv().is_ok() {
        return Err(Failure::Cancelled);
    }
    let (route, call, id, input, state) = unblock(move || {
        let (call, id, input) = route.reserve(&scope, request)?;
        Ok::<_, Failure>((route, call, id, input, scope.state))
    })
    .await?;
    let (tx, rx) = flume::bounded(PROVIDER_QUEUE);
    let (finish, finished) = flume::bounded::<()>(0);
    let provider = async {
        let started = Instant::now();
        let stop = async {
            if cancel.recv_async().await.is_err() {
                pending::<()>().await;
            }
            Err(AgentError::Cancelled)
        };
        let timeout = async {
            Timer::after(PROVIDER_TIMEOUT).await;
            Err(AgentError::Timeout {
                secs: PROVIDER_TIMEOUT.as_secs(),
            })
        };
        let request = async {
            route
                .provider
                .stream_message(
                    &route.model,
                    &call.messages,
                    &call.system,
                    &call.tools,
                    &tx,
                    call.options,
                    None,
                )
                .await
        };
        let result = or(stop, or(timeout, request)).await;
        drop(finish);
        (result, started.elapsed())
    };
    let relay = async {
        let mut encoder = Encoder::default();
        let mut connected = true;
        let mut pinned = true;
        while let Some(event) = or(async { rx.recv_async().await.ok() }, async {
            let _ = finished.recv_async().await;
            None
        })
        .await
        {
            if let ProviderEvent::ProviderAccountRouted {
                provider_account,
                switch,
            } = &event
            {
                pinned &= switch.is_none() && route.matches(provider_account);
            }
            if let Some(event) = encoder.event(event)
                && connected
                && pinned
            {
                connected = send(events, event).await;
            }
        }
        (encoder, pinned)
    };
    let ((result, elapsed), (encoder, pinned)) = zip(provider, relay).await;
    let response = result.as_ref().ok().filter(|_| pinned);
    let usage = response.and_then(|response| route.usage(response, elapsed));
    let valid = usage.is_some()
        && response.is_some_and(|r| {
            r.usage.total_input() <= input && r.usage.output <= u64::from(route.output_cap)
        });
    let outcome = usage.map_or(Outcome::Unresolved, |usage| Outcome::Known {
        usage,
        retryable: false,
    });
    unblock(move || {
        UsageLedger::open(&state)
            .map_err(|_| INTERNAL)?
            .settle_inference(&id, &outcome)
            .map_err(|_| INTERNAL)
    })
    .await?;
    if result.is_ok() && !valid {
        return Err(INTERNAL);
    }
    Ok(encoder.finish(result))
}

pub async fn dispatch(
    route: Route,
    scope: Scope,
    request: Request,
    events: Sender<Event>,
    cancel: Receiver<()>,
) -> Result<(), Failure> {
    let (done, completion) = flume::bounded(1);
    smol::spawn(async move {
        let terminal = run(route, scope, request, &events, cancel)
            .await
            .unwrap_or_else(|failure| Event::Failed { failure });
        let result = match &terminal {
            Event::Failed { failure } => Err(failure.clone()),
            _ => Ok(()),
        };
        send(&events, terminal).await;
        let _ = done.try_send(result);
    })
    .detach();
    completion.recv_async().await.unwrap_or(Err(INTERNAL))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use caudra_storage::StateDir;
    use caudra_storage::id::{CallId, ComputerId, NodeId, RequestId};
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{ALL_SPACES, ItemKind, NewSpace, Space};
    use caudra_storage::usage_ledger::inference::{
        Amounts, Attempt, Limits, Machine, Outcome, Quota, Receipt,
    };
    use caudra_storage::usage_ledger::{LedgerPurpose, UsageLedger};
    use flume::{Receiver, Sender};
    use futures_lite::future::zip;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        Backend, DENIED, FIRST_ATTEMPT, IMAGE_TOKENS, INPUT_OVERHEAD, INTERNAL,
        LONG_CONTEXT_WINDOW, Route, Scope, UNSUPPORTED, dispatch,
    };
    use crate::computer::{Event, Failure, Request};
    use crate::provider::{BoxFuture, Provider};
    use crate::provider_accounts::{ProviderAccountTier, RoutedProviderAccount, SelectionMode};
    use crate::{
        AgentError, Billing, CacheKey, Message, Model, ModelFamily, ModelInfo, ModelPricing,
        PricingTier, ProviderEvent, RequestOptions, StreamResponse, ThinkingConfig,
        ThinkingSupport, TokenUsage, WireRequest,
    };

    const SLUG: &str = "fixture";
    const ACCOUNT: &str = "work";
    const URL: &str = "http://127.0.0.1/v1/chat/completions";
    const CAP: u32 = 20;
    const WINDOW: u32 = 100;
    const BUDGET: u32 = 50_000;
    const MAXIMUM: Amounts = Amounts {
        tokens: 120,
        cost_micros: 1_200,
    };
    const COUNTS: TokenUsage = TokenUsage {
        input: 10,
        cache_creation: 3,
        cache_read: 12,
        output: 5,
        reasoning: 2,
    };
    const TEXT: &str = "done";

    enum Reply {
        Success,
        Wait(Receiver<()>),
        Error,
        NoUsage,
        Uncapped,
        WrongAccount,
    }

    struct Fake {
        calls: AtomicUsize,
        reply: Reply,
    }

    impl Provider for Fake {
        fn wire_request(
            &self,
            model: &Model,
            _: &[Message],
            _: &str,
            _: &Value,
            _: &RequestOptions,
            _: Option<&CacheKey>,
        ) -> Result<WireRequest, AgentError> {
            let cap = if matches!(self.reply, Reply::Uncapped) {
                None
            } else {
                model.max_output_tokens
            };
            Ok(WireRequest::post(
                URL.into(),
                json!({
                    "model": model.id, "stream": true, "stream_options": {"include_usage": true}, "max_tokens": cap,
                }),
            ))
        }

        fn stream_message<'a>(
            &'a self,
            model: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            tx: &'a Sender<ProviderEvent>,
            opts: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                assert_eq!(model.max_output_tokens, Some(CAP));
                assert_eq!(opts.thinking, ThinkingConfig::Off);
                assert!(!opts.fast && opts.cross.is_none());
                assert_eq!(opts.purpose, Some(LedgerPurpose::Incognito.storage_name()));
                tx.send_async(ProviderEvent::ResponseHead).await?;
                match &self.reply {
                    Reply::Wait(gate) => gate.recv_async().await.unwrap(),
                    Reply::Error => {
                        return Err(AgentError::Config {
                            message: ACCOUNT.into(),
                        });
                    }
                    Reply::NoUsage => return Ok(StreamResponse::default()),
                    _ => {}
                }
                tx.send_async(ProviderEvent::TextDelta { text: TEXT.into() })
                    .await?;
                Ok(StreamResponse {
                    usage: COUNTS,
                    provider_account: matches!(self.reply, Reply::WrongAccount).then(|| {
                        RoutedProviderAccount {
                            provider: SLUG.into(),
                            name: TEXT.into(),
                            billing: Billing::Api,
                            mode: SelectionMode::Pinned,
                            left_percent: None,
                            tightest_window: None,
                            tier: ProviderAccountTier::Healthy,
                            pool_size: 1,
                        }
                    }),
                    ..StreamResponse::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    struct Fixture {
        _dir: TempDir,
        fake: Arc<Fake>,
        route: Route,
        scope: Scope,
        request: Request,
    }

    impl Fixture {
        fn new(reply: Reply) -> Self {
            let dir = TempDir::new().unwrap();
            let fake = Arc::new(Fake {
                calls: AtomicUsize::new(0),
                reply,
            });
            let model = Model {
                model_revision: 0,
                manifest: None,
                entry: None,
                id: TEXT.into(),
                provider: SLUG.into(),
                family: ModelFamily::Generic,
                supports_tool_examples_override: None,
                thinking_override: Some(ThinkingSupport::Yes),
                supports_vision_override: None,
                supports_cache_breakpoints_override: None,
                supports_pdf: false,
                pricing: ModelPricing {
                    input: 2.0,
                    output: 5.0,
                    cache_write: 3.0,
                    cache_read: 1.0,
                    fast: None,
                    tiers: vec![PricingTier {
                        above: 20,
                        input: 4.0,
                        output: 10.0,
                        cache_write: 10.0,
                        cache_read: 2.0,
                        fast: None,
                    }]
                    .into(),
                },
                dated_rates: None,
                discovered_free: false,
                catalog_free: false,
                max_output_tokens: Some(WINDOW),
                context_window: WINDOW,
                window_excludes_output: false,
                thinking_fields: None,
                reasoning_options: Default::default(),
                billing: Billing::Api,
            };
            let request = Request::new(
                &model,
                &[Message::user(TEXT.into())],
                "",
                &Value::Null,
                &RequestOptions {
                    thinking: ThinkingConfig::Budget(u32::MAX),
                    fast: true,
                    ..RequestOptions::default()
                },
            )
            .unwrap();
            let route = Route {
                provider: fake.clone(),
                model,
                slug: SLUG.into(),
                account: ACCOUNT.into(),
                billing: Billing::Api,
                options: RequestOptions::default(),
                output_cap: CAP,
                backend: Backend::OpenAiCompatible,
            };
            let quota = Quota {
                maximum: MAXIMUM,
                attempts: 2,
                concurrent: 1,
            };
            let scope = Scope {
                state: StateDir::from_path(dir.path().to_owned()),
                limits: Limits {
                    period: 0..i64::MAX as u64,
                    computer: quota.clone(),
                    parent: quota,
                },
                machine: Machine {
                    host: NodeId::generate(),
                    computer: ComputerId::generate(),
                },
                guest: NodeId::generate(),
                parent: CallId::generate(),
                request: RequestId::generate(),
                purpose: LedgerPurpose::Incognito,
            };
            Self {
                _dir: dir,
                fake,
                route,
                scope,
                request,
            }
        }

        fn receipt(&self) -> Option<Receipt> {
            UsageLedger::open(&self.scope.state)
                .unwrap()
                .inference_receipt(&Attempt {
                    machine: self.scope.machine.clone(),
                    request: self.scope.request,
                    number: FIRST_ATTEMPT,
                })
                .unwrap()
        }

        async fn run(&self) -> (Result<(), Failure>, Vec<Event>) {
            let (events, rx) = flume::bounded(4);
            let result = dispatch(
                self.route.clone(),
                self.scope.clone(),
                self.request.clone(),
                events,
                flume::bounded(1).1,
            )
            .await;
            (result, rx.drain().collect())
        }
    }

    #[test_case(false, 10, 0, INPUT_OVERHEAD + 10; "short_request")]
    #[test_case(false, 10, 1, INPUT_OVERHEAD + IMAGE_TOKENS + 10; "image")]
    #[test_case(false, u64::from(BUDGET), 0, BUDGET.into(); "window_the_provider_enforces")]
    #[test_case(true, u64::from(BUDGET), 0, INPUT_OVERHEAD + u64::from(BUDGET); "past_a_prompt_budget")]
    #[test_case(true, u64::MAX / 2, 0, LONG_CONTEXT_WINDOW.into(); "all_the_provider_takes")]
    fn a_request_reserves_the_most_its_bytes_may_cost(
        budget: bool,
        bytes: u64,
        images: u64,
        input: u64,
    ) {
        let mut route = Fixture::new(Reply::Success).route;
        route.model.context_window = BUDGET;
        route.model.window_excludes_output = budget;
        assert_eq!(route.input_bound(bytes, images), input);
        assert_eq!(route.amounts(input).unwrap().tokens, input + u64::from(CAP));
    }

    #[test]
    fn a_request_past_the_prompt_budget_is_refused_before_it_is_sent() {
        let mut fixture = Fixture::new(Reply::Success);
        fixture.route.model.window_excludes_output = true;
        let (result, _) = smol::block_on(fixture.run());
        assert_eq!(result, Err(DENIED));
        assert_eq!(fixture.fake.calls.load(Ordering::SeqCst), 0);
        assert!(fixture.receipt().is_none());
    }

    #[test]
    fn tiers_include_cached_input_and_reasoning_is_not_billed_twice() {
        let fixture = Fixture::new(Reply::Success);
        let (result, events) = smol::block_on(fixture.run());
        result.unwrap();
        assert!(
            matches!(events.as_slice(), [Event::ResponseHead, Event::TextDelta { text }, Event::Done { answer }]
            if text == TEXT && answer.usage == COUNTS)
        );
        let receipt = fixture.receipt().unwrap();
        assert!(receipt.ephemeral);
        assert_eq!(receipt.reservation.maximum, MAXIMUM);
        assert_eq!(receipt.reservation.account, ACCOUNT);
        let Some(Outcome::Known {
            usage,
            retryable: false,
        }) = receipt.outcome
        else {
            panic!()
        };
        assert_eq!(
            (
                usage.input,
                usage.cache_creation,
                usage.cache_read,
                usage.output,
                usage.reasoning
            ),
            (10, 3, 12, 5, 2)
        );
        assert_eq!(usage.cost_micros, 144);
        assert_eq!(smol::block_on(fixture.run()).0, Err(DENIED));
        assert_eq!(fixture.fake.calls.load(Ordering::SeqCst), 1);
    }

    #[test_case(|home| home.paused = true ; "a_paused_space")]
    #[test_case(|home| home.limits = serde_json::from_value(json!({
        "provider_accounts": {"except": [format!("{SLUG}:{ACCOUNT}")]}
    }))
    .unwrap() ; "a_blocked_account")]
    fn a_computer_sends_nothing_its_space_refuses(edit: fn(&mut Space)) {
        let fixture = Fixture::new(Reply::Success);
        let database = SessionDatabase::open_state(&fixture.scope.state).unwrap();
        let spaces = database.spaces();
        let home = NewSpace {
            name: TEXT.into(),
            parent: ALL_SPACES,
            limits: Default::default(),
            default_mode: None,
        };
        let home = spaces.create(home, ACCOUNT).unwrap().id;
        let computer = fixture.scope.machine.computer.to_string();
        spaces
            .set_home(ItemKind::Computer, &computer, home, ACCOUNT)
            .unwrap();
        spaces.update(home, None, ACCOUNT, edit).unwrap();

        assert_eq!(smol::block_on(fixture.run()).0, Err(DENIED));
        assert!(fixture.receipt().is_none());
        assert_eq!(fixture.fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test_case(true ; "explicit_cancel_holds_unknown_cost")]
    #[test_case(false ; "lost_guest_does_not_lose_usage")]
    fn concurrent_request_is_denied_until_settlement(cancel: bool) {
        let (release, gate) = flume::bounded(1);
        let mut fixture = Fixture::new(Reply::Wait(gate));
        let (events, rx) = flume::bounded(1);
        let (stop, signal) = flume::bounded(1);
        let run = dispatch(
            fixture.route.clone(),
            fixture.scope.clone(),
            fixture.request.clone(),
            events,
            signal,
        );
        let concurrent = async {
            assert_eq!(rx.recv_async().await.unwrap(), Event::ResponseHead);
            drop(rx);
            let request = fixture.scope.request;
            fixture.scope.request = RequestId::generate();
            assert_eq!(fixture.run().await.0, Err(DENIED));
            fixture.scope.request = request;
            if cancel {
                stop.send_async(()).await.unwrap()
            } else {
                release.send_async(()).await.unwrap()
            }
        };
        let (result, ()) = smol::block_on(zip(run, concurrent));
        let outcome = fixture.receipt().unwrap().outcome;
        if cancel {
            assert_eq!(result, Err(Failure::Cancelled));
            assert_eq!(outcome, Some(Outcome::Unresolved));
        } else {
            result.unwrap();
            assert!(matches!(
                outcome,
                Some(Outcome::Known {
                    retryable: false,
                    ..
                })
            ));
        }
        assert_eq!(fixture.fake.calls.load(Ordering::SeqCst), 1);
    }

    #[test_case(Reply::Error ; "provider_error_is_sanitized")]
    #[test_case(Reply::NoUsage ; "missing_usage_is_not_free")]
    #[test_case(Reply::WrongAccount ; "wrong_account_is_not_attributed_to_the_pin")]
    fn ambiguous_failure_holds_the_reservation_and_never_replays(reply: Reply) {
        let fixture = Fixture::new(reply);
        let (result, events) = smol::block_on(fixture.run());
        assert_eq!(result, Err(INTERNAL));
        assert_eq!(events.last(), Some(&Event::Failed { failure: INTERNAL }));
        assert_eq!(
            fixture.receipt().unwrap().outcome,
            Some(Outcome::Unresolved)
        );
        assert_eq!(smol::block_on(fixture.run()).0, Err(DENIED));
        assert_eq!(fixture.fake.calls.load(Ordering::SeqCst), 1);
    }

    #[test_case(Reply::Uncapped, |_| {} ; "missing_wire_cap")]
    #[test_case(Reply::Success, |f| f.request.model = SLUG.into() ; "wrong_guest_model")]
    #[test_case(Reply::Success, |f| f.route.slug = ACCOUNT.into() ; "wrong_provider")]
    #[test_case(Reply::Success, |f| f.route.backend = Backend::Anthropic ; "wrong_protocol")]
    #[test_case(Reply::Success, |f| f.route.billing = Billing::Subscription ; "wrong_billing_class")]
    #[test_case(Reply::Success, |f| f.route.model.pricing.input = f64::NAN ; "non_finite_rate")]
    #[test_case(Reply::Success, |f| f.route.model.max_output_tokens = None ; "unknown_model_limit")]
    #[test_case(Reply::Success, |f| f.route.model.pricing = ModelPricing::ZERO ; "unknown_price")]
    fn refuses_before_reserving(reply: Reply, change: fn(&mut Fixture)) {
        let mut fixture = Fixture::new(reply);
        change(&mut fixture);
        assert_eq!(smol::block_on(fixture.run()).0, Err(UNSUPPORTED));
        assert!(fixture.receipt().is_none());
        assert_eq!(fixture.fake.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn explicitly_free_local_holds_one_micro_and_settles_zero() {
        let mut fixture = Fixture::new(Reply::Success);
        fixture.route.model.pricing = ModelPricing::ZERO;
        fixture.route.backend = Backend::Local;
        smol::block_on(fixture.run()).0.unwrap();
        let receipt = fixture.receipt().unwrap();
        assert_eq!(receipt.reservation.maximum.cost_micros, 1);
        assert!(
            matches!(receipt.outcome, Some(Outcome::Known { usage, .. }) if usage.cost_micros == 0)
        );
    }

    #[cfg(target_os = "linux")]
    mod own_config {
        use std::env;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        use std::process::Command;
        use std::sync::mpsc::{self, Receiver};
        use std::thread;
        use std::time::Duration;

        use caudra_config::providers::ProvidersFile;
        use serde_json::from_value;

        use super::*;
        use crate::computer::meter::choices;
        use crate::provider_accounts::registry::KEYLESS_PROVIDER_ACCOUNT;

        const CHILD_ENV: &str = "CAUDRA_TEST_COMPUTER_METER";
        const TEST: &str =
            "computer::meter::tests::own_config::a_pinned_local_model_is_called_once";
        const RAN_ONE: &str = "1 passed";
        const SPEC: &str = "fixture/done";
        const REMOTE_URL: &str = "http://192.0.2.1/v1";
        const KEY: &str = "test-key-not-a-secret";
        const WAIT: Duration = Duration::from_secs(5);
        const OK: &str = "200 OK";
        const BUSY: &str = "503 Service Unavailable";
        const ANSWER: &str = concat!(
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"}}]}\n\n",
            "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n",
        );

        fn serve(status: &'static str) -> (String, Receiver<(String, Value)>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
            let (sent, received) = mpsc::channel();
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    stream.set_read_timeout(Some(WAIT)).unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut head = String::new();
                    while !head.ends_with("\r\n\r\n") {
                        assert_ne!(reader.read_line(&mut head).unwrap(), 0);
                    }
                    head.make_ascii_lowercase();
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .unwrap();
                    let mut body = vec![0; length.trim().parse().unwrap()];
                    reader.read_exact(&mut body).unwrap();
                    sent.send((head, serde_json::from_slice(&body).unwrap()))
                        .unwrap();
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ANSWER}",
                        ANSWER.len()
                    )
                    .unwrap();
                }
            });
            (base_url, received)
        }

        fn define(base_url: &str, change: impl FnOnce(&mut Value)) {
            let mut provider = json!({
                "protocol": "openai", "base_url": base_url, "api_key": "",
                "models": [{
                    "id": TEXT, "context_window": WINDOW, "max_output_tokens": WINDOW,
                    "pricing_input": 0.0, "pricing_output": 0.0,
                }],
            });
            change(&mut provider);
            let mut file = ProvidersFile::load().unwrap();
            file.upsert(SLUG.to_owned(), from_value(provider).unwrap())
                .unwrap();
            file.save().unwrap();
        }

        fn refusal(fixture: &Fixture, account: &str, cap: u32) -> Option<Failure> {
            Route::pinned(&fixture.scope.state, SPEC, account, cap).err()
        }

        #[test]
        fn a_pinned_local_model_is_called_once() {
            if env::var_os(CHILD_ENV).is_none() {
                let root = TempDir::new().unwrap();
                let output = Command::new(env::current_exe().unwrap())
                    .args(["--exact", TEST, "--nocapture"])
                    .env(CHILD_ENV, "1")
                    .env("HOME", root.path())
                    .env("XDG_CONFIG_HOME", root.path().join("config"))
                    .env_remove("CAUDRA_NAMESPACE")
                    .output()
                    .unwrap();
                assert!(output.status.success(), "{output:?}");
                assert!(
                    String::from_utf8_lossy(&output.stdout).contains(RAN_ONE),
                    "{output:?}"
                );
                return;
            }

            for (status, answered) in [(OK, true), (BUSY, false)] {
                let (base_url, requests) = serve(status);
                define(&base_url, |_| {});
                let mut fixture = Fixture::new(Reply::Success);
                fixture.route =
                    Route::pinned(&fixture.scope.state, SPEC, KEYLESS_PROVIDER_ACCOUNT, CAP)
                        .unwrap();
                let offered = choices(&fixture.scope.state);
                assert_eq!(offered.len(), 1, "{offered:?}");
                assert_eq!(offered[0].model, SPEC);
                assert_eq!(offered[0].account, KEYLESS_PROVIDER_ACCOUNT);
                assert_eq!(offered[0].max_output, WINDOW);
                assert_eq!(
                    fixture.route.maximum(),
                    Ok(Amounts {
                        tokens: MAXIMUM.tokens,
                        cost_micros: 1,
                    })
                );
                let (result, _) = smol::block_on(fixture.run());

                let (head, body) = requests.recv_timeout(WAIT).unwrap();
                assert!(!head.contains("authorization:"), "{head}");
                assert_eq!(body["max_tokens"], CAP);
                assert!(requests.try_recv().is_err());
                let outcome = fixture.receipt().unwrap().outcome;
                assert_eq!(result.is_ok(), answered, "{result:?}");
                if answered {
                    assert!(matches!(
                        outcome,
                        Some(Outcome::Known { usage, .. })
                            if (usage.input, usage.output, usage.cost_micros) == (10, 5, 0)
                    ));
                } else {
                    assert_eq!(outcome, Some(Outcome::Unresolved));
                }
                assert_eq!(fixture.fake.calls.load(Ordering::SeqCst), 0);
            }

            let (base_url, requests) = serve(OK);
            let fixture = Fixture::new(Reply::Success);
            define(&base_url, |_| {});
            assert_eq!(refusal(&fixture, ACCOUNT, CAP), Some(DENIED));
            for cap in [0, WINDOW + 1] {
                assert_eq!(
                    refusal(&fixture, KEYLESS_PROVIDER_ACCOUNT, cap),
                    Some(UNSUPPORTED)
                );
            }
            define(&base_url, |provider| provider["api_key"] = json!(KEY));
            assert_eq!(choices(&fixture.scope.state), []);
            assert!(refusal(&fixture, KEYLESS_PROVIDER_ACCOUNT, CAP).is_some());
            define(&base_url, |provider| {
                provider["models"][0]
                    .as_object_mut()
                    .unwrap()
                    .remove("pricing_output");
            });
            assert_eq!(
                refusal(&fixture, KEYLESS_PROVIDER_ACCOUNT, CAP),
                Some(UNSUPPORTED)
            );
            define(REMOTE_URL, |_| {});
            assert_eq!(
                refusal(&fixture, KEYLESS_PROVIDER_ACCOUNT, CAP),
                Some(UNSUPPORTED)
            );
            assert!(requests.try_recv().is_err());
        }
    }
}
