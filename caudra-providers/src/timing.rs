//! How long each streamed response took, measured where every provider looks
//! the same. [`timed`] wraps the provider `provider_for_slug` builds. It sends
//! a request only when its space lets it, charges the space for it, and, once
//! [`install_timing_sink`] named a sink, reports one [`ResponseTiming`] per
//! `stream_message`, however it ended.

use std::collections::HashMap;
use std::env;
use std::str::FromStr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};

use caudra_config::providers::{ProvidersConfig, base_url_env_var};
use flume::Sender;
use futures_lite::future;
use serde_json::Value;
use url::Url;

use crate::model::{Model, ModelInfo, TokenUsage};
use crate::model_data::Current;
use crate::provider::{BoxFuture, CacheWarm, Provider, ProviderKind, RefusedRequest, WireRequest};
use crate::provider_accounts::Failover;
use crate::providers::aperture;
use crate::providers::local::{LLAMACPP, OLLAMA};
use crate::spending::{Bill, Charge, ChargedWarm, as_sent};
use crate::{
    AgentError, CacheKey, Message, ProviderEvent, ProviderUsage, ReasoningTransport,
    RequestOptions, StreamResponse,
};

static SINK: OnceLock<Sender<ResponseTiming>> = OnceLock::new();
/// Responses each endpoint is streaming in this process right now.
static IN_FLIGHT: LazyLock<Mutex<HashMap<TimedEndpoint, Arc<AtomicU32>>>> =
    LazyLock::new(Mutex::default);

/// Where a response came from, as finely as its speed can differ.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TimedEndpoint {
    pub provider: String,
    /// `scheme://host[:port]` of a server the user pointed Caudra at, such as
    /// a local llama.cpp or a `providers.toml` entry. `None` for a hosted
    /// provider at its built-in address.
    pub origin: Option<String>,
    pub model: String,
    pub fast: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimingOutcome {
    Completed,
    Errored,
    Cancelled,
}

/// One streamed response. Every offset counts from the moment the request was
/// let out, on the monotonic clock, so it includes whatever the provider does
/// before sending, such as refreshing an expired OAuth token and sending again
/// after the server refused it. No event tells those apart from the request
/// itself: they land in the fitted overhead, and the rare response they slow
/// down weighs little in a robust fit.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponseTiming {
    pub endpoint: TimedEndpoint,
    /// The thinking setting the request went out with, `None` when off.
    pub effort: Option<String>,
    pub purpose: Option<&'static str>,
    pub outcome: TimingOutcome,
    /// When the server answered with a success status.
    pub head: Option<Duration>,
    /// The first event that is neither routing nor the head.
    pub first_event: Option<Duration>,
    pub first_content: Option<Duration>,
    /// The first content that is not reasoning: text or a tool call.
    pub first_visible: Option<Duration>,
    pub last_content: Option<Duration>,
    pub done: Duration,
    pub content_events: u32,
    pub thinking_bytes: u64,
    /// Bytes of text and tool calls.
    pub visible_bytes: u64,
    /// More than one means the provider sent the request again on its own,
    /// so the offsets mix attempts.
    pub heads: u32,
    pub prompt_progress: bool,
    /// Responses this process was streaming from the endpoint when this one
    /// started, counting itself.
    pub in_flight: u32,
    /// What the response was billed, only when it completed.
    pub usage: Option<TokenUsage>,
}

/// Where every timing goes from now on. Only the first call takes effect.
pub fn install_timing_sink(sender: Sender<ResponseTiming>) {
    let _ = SINK.set(sender);
}

/// `inner`, holding every request to its space and reporting a timing for
/// every response once a sink is installed.
pub(crate) fn timed(slug: &str, inner: Box<dyn Provider>) -> Box<dyn Provider> {
    Box::new(Timed {
        inner,
        slug: slug.to_owned(),
        origin: OnceLock::new(),
    })
}

/// [`timed`] for tests outside this crate, which cannot reach it.
#[cfg(debug_assertions)]
pub fn timed_for_tests(slug: &str, inner: Box<dyn Provider>) -> Box<dyn Provider> {
    timed(slug, inner)
}

struct Timed {
    inner: Box<dyn Provider>,
    slug: String,
    /// Resolved on the first timed response, so building a provider only to
    /// ask whether it is available never reads `providers.toml` for it.
    origin: OnceLock<Option<String>>,
}

impl Timed {
    #[allow(clippy::too_many_arguments)]
    async fn stream_timed<'a>(
        &'a self,
        sink: Option<&'a Sender<ResponseTiming>>,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        mut opts: RequestOptions,
        cache_key: Option<&'a CacheKey>,
    ) -> Result<StreamResponse, AgentError> {
        let bill = Bill::open(model, messages, system, tools, &mut opts).await?;
        let mut probe = Probe {
            report: sink.map(|sink| Report::new(sink, self, model, &opts)),
            bill: Some(bill),
            started: Instant::now(),
            marks: Marks::default(),
        };
        let started = probe.started;
        let (relay_tx, relay_rx) = flume::unbounded();
        let send = async {
            let result = self
                .inner
                .stream_message(model, messages, system, tools, &relay_tx, opts, cache_key)
                .await;
            drop(relay_tx);
            result
        };
        let marks = &mut probe.marks;
        let forward = async move {
            while let Ok(event) = relay_rx.recv_async().await {
                marks.observe(&event, started.elapsed());
                if event_tx.send_async(event).await.is_err() {
                    break;
                }
            }
        };
        let (result, ()) = future::zip(send, forward).await;
        if let (Err(AgentError::Refused(refusal)), Some(bill)) = (&result, &probe.bill) {
            bill.space.refuse(refusal.as_ref().clone());
        }
        probe.finish(&result).await;
        result
    }
}

/// One response counted in flight to its endpoint until it drops.
struct InFlight {
    counter: Arc<AtomicU32>,
    /// The count when it started, itself included.
    at_start: u32,
}

impl InFlight {
    fn enter(endpoint: &TimedEndpoint) -> Self {
        let counter = {
            let mut counters = IN_FLIGHT.lock().unwrap_or_else(|error| error.into_inner());
            match counters.get(endpoint) {
                Some(counter) => Arc::clone(counter),
                None => Arc::clone(counters.entry(endpoint.clone()).or_default()),
            }
        };
        let at_start = counter.fetch_add(1, Ordering::Relaxed).saturating_add(1);
        Self { counter, at_start }
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Armed while a response streams: dropping it before [`Probe::finish`]
/// reports the response as cancelled and charges what had arrived of it.
struct Probe<'a> {
    report: Option<Report<'a>>,
    bill: Option<Bill<'a>>,
    started: Instant,
    marks: Marks,
}

impl Probe<'_> {
    async fn finish(&mut self, result: &Result<StreamResponse, AgentError>) {
        let (outcome, usage) = match result {
            Ok(response) => (TimingOutcome::Completed, Some(response.usage)),
            Err(AgentError::Cancelled) => (TimingOutcome::Cancelled, None),
            Err(_) => (TimingOutcome::Errored, None),
        };
        self.report(outcome, usage);
        if let Some(charge) = self.charge(usage) {
            charge.settled().await;
        }
    }

    fn report(&mut self, outcome: TimingOutcome, usage: Option<TokenUsage>) {
        if let Some(report) = self.report.take() {
            report.send(self.started.elapsed(), &self.marks, outcome, usage);
        }
    }

    /// Charges the response what it was billed, or an estimate when nobody
    /// said and the provider had begun to answer.
    fn charge(&mut self, usage: Option<TokenUsage>) -> Option<Charge> {
        let bill = self.bill.take()?;
        match usage {
            Some(usage) if usage != TokenUsage::default() => Some(bill.charge(&usage)),
            None if !self.marks.answered() => None,
            _ => {
                let streamed = self.marks.thinking_bytes + self.marks.visible_bytes;
                Some(bill.charge_estimate(streamed))
            }
        }
    }
}

impl Drop for Probe<'_> {
    fn drop(&mut self) {
        self.report(TimingOutcome::Cancelled, None);
        self.charge(None);
    }
}

/// What a response's timing says beside its offsets.
struct Report<'a> {
    sink: &'a Sender<ResponseTiming>,
    endpoint: TimedEndpoint,
    in_flight: InFlight,
    effort: Option<String>,
    purpose: Option<&'static str>,
}

impl<'a> Report<'a> {
    fn new(
        sink: &'a Sender<ResponseTiming>,
        timed: &'a Timed,
        model: &'a Model,
        opts: &RequestOptions,
    ) -> Self {
        let sent = opts.clamped(model);
        let endpoint = TimedEndpoint {
            provider: timed.slug.clone(),
            origin: timed
                .origin
                .get_or_init(|| endpoint_origin(&timed.slug))
                .clone(),
            model: model.id.clone(),
            fast: sent.fast,
        };
        Self {
            sink,
            in_flight: InFlight::enter(&endpoint),
            endpoint,
            effort: sent
                .thinking
                .is_enabled()
                .then(|| sent.thinking.to_string()),
            purpose: sent.purpose,
        }
    }

    fn send(
        self,
        done: Duration,
        marks: &Marks,
        outcome: TimingOutcome,
        usage: Option<TokenUsage>,
    ) {
        let _ = self.sink.try_send(ResponseTiming {
            endpoint: self.endpoint,
            effort: self.effort,
            purpose: self.purpose,
            outcome,
            head: marks.head,
            first_event: marks.first_event,
            first_content: marks.first_content,
            first_visible: marks.first_visible,
            last_content: marks.last_content,
            done,
            content_events: marks.content_events,
            thinking_bytes: marks.thinking_bytes,
            visible_bytes: marks.visible_bytes,
            heads: marks.heads,
            prompt_progress: marks.prompt_progress,
            in_flight: self.in_flight.at_start,
            usage,
        });
    }
}

#[derive(Default)]
struct Marks {
    head: Option<Duration>,
    first_event: Option<Duration>,
    first_content: Option<Duration>,
    first_visible: Option<Duration>,
    last_content: Option<Duration>,
    content_events: u32,
    thinking_bytes: u64,
    visible_bytes: u64,
    heads: u32,
    prompt_progress: bool,
}

impl Marks {
    /// Whether the provider took the request, so it bills for it.
    fn answered(&self) -> bool {
        self.head.is_some() || self.first_event.is_some()
    }

    fn observe(&mut self, event: &ProviderEvent, at: Duration) {
        match event {
            ProviderEvent::ResponseHead => {
                self.head.get_or_insert(at);
                self.heads = self.heads.saturating_add(1);
                return;
            }
            ProviderEvent::ProviderAccountRouted { .. }
            | ProviderEvent::ProviderAccountRefused(_)
            | ProviderEvent::ToolAliases { .. } => {
                return;
            }
            ProviderEvent::PromptProgress { .. } => self.prompt_progress = true,
            ProviderEvent::ThinkingDelta { text } => {
                self.thinking_bytes = self.thinking_bytes.saturating_add(text.len() as u64);
            }
            ProviderEvent::TextDelta { text: streamed }
            | ProviderEvent::ToolUseStart { name: streamed, .. }
            | ProviderEvent::ToolInputDelta {
                delta: streamed, ..
            } => {
                self.visible_bytes = self.visible_bytes.saturating_add(streamed.len() as u64);
            }
            ProviderEvent::ToolInputReady { .. }
            | ProviderEvent::ThinkingProgress { .. }
            | ProviderEvent::ThinkingBoundary => {}
        }
        self.first_event.get_or_insert(at);
        let visible = matches!(
            event,
            ProviderEvent::TextDelta { .. }
                | ProviderEvent::ToolUseStart { .. }
                | ProviderEvent::ToolInputDelta { .. }
        );
        if visible || matches!(event, ProviderEvent::ThinkingDelta { .. }) {
            self.first_content.get_or_insert(at);
            self.last_content = Some(at);
            self.content_events = self.content_events.saturating_add(1);
        }
        if visible {
            self.first_visible.get_or_insert(at);
        }
    }
}

/// The origin of a base URL the user set for `slug`, if any.
fn endpoint_origin(slug: &str) -> Option<String> {
    let configured = || {
        ProvidersConfig::load()
            .get(slug)
            .and_then(|definition| definition.base_url.clone())
    };
    let set = |name: &str| env::var(name).ok().filter(|value| !value.trim().is_empty());
    origin(&base_url(slug, configured, set)?)
}

/// The base URL `slug` reaches, as its provider resolves it, from what
/// `providers.toml` configures and what the environment variable `env`
/// names sets.
fn base_url(
    slug: &str,
    configured: impl Fn() -> Option<String>,
    env: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    match ProviderKind::from_str(slug) {
        Ok(ProviderKind::Ollama) => configured().or_else(|| env(OLLAMA.host_env)),
        Ok(ProviderKind::LlamaCpp) => configured().or_else(|| env(LLAMACPP.host_env)),
        Ok(ProviderKind::Aperture) => env(aperture::HOST_ENV).or_else(configured),
        _ => env(&base_url_env_var(slug)).or_else(configured),
    }
}

/// `scheme://host[:port]` alone: never a path, a query, or credentials.
fn origin(base_url: &str) -> Option<String> {
    let origin = Url::parse(base_url.trim()).ok()?.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

impl Provider for Timed {
    fn same_model_route(&self, model: &Model, data: &Current) -> bool {
        self.inner.same_model_route(model, data)
    }

    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        opts: RequestOptions,
        cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(self.stream_timed(
            SINK.get(),
            model,
            messages,
            system,
            tools,
            event_tx,
            opts,
            cache_key,
        ))
    }

    fn refuses(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        self.inner.refuses(model, &as_sent(model, opts))
    }

    fn refuses_new_call(&self, model: &Model, opts: &RequestOptions) -> Option<String> {
        self.inner.refuses_new_call(model, &as_sent(model, opts))
    }

    fn wire_request(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Result<WireRequest, AgentError> {
        let opts = as_sent(model, opts);
        self.inner
            .wire_request(model, messages, system, tools, &opts, cache_key)
    }

    fn cache_warmer(
        &self,
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Option<Box<dyn CacheWarm>> {
        let opts = as_sent(model, opts);
        let inner = self
            .inner
            .cache_warmer(model, messages, system, tools, &opts, cache_key)?;
        Some(Box::new(ChargedWarm::new(inner, model, opts)))
    }

    fn cache_warm_ttl(
        &self,
        model: &Model,
        opts: &RequestOptions,
        cache_key: Option<&CacheKey>,
    ) -> Option<Duration> {
        self.inner
            .cache_warm_ttl(model, &as_sent(model, opts), cache_key)
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        self.inner.list_models()
    }

    fn fetch_usage(&self) -> BoxFuture<'_, Result<Option<ProviderUsage>, AgentError>> {
        self.inner.fetch_usage()
    }

    fn fetch_quota(&self) -> BoxFuture<'_, Result<Option<ProviderUsage>, AgentError>> {
        self.inner.fetch_quota()
    }

    fn refresh_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        self.inner.refresh_auth()
    }

    fn renew_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        self.inner.renew_auth()
    }

    fn reload_auth(&self) -> BoxFuture<'_, Result<(), AgentError>> {
        self.inner.reload_auth()
    }

    fn reload_auth_if_changed(&self) -> BoxFuture<'_, Result<bool, AgentError>> {
        self.inner.reload_auth_if_changed()
    }

    fn failover<'a>(&'a self, request: RefusedRequest<'a>) -> BoxFuture<'a, Failover> {
        self.inner.failover(request)
    }

    fn adjust_model(&self, model: &mut Model) {
        self.inner.adjust_model(model);
    }

    fn reasoning_transport(&self, model: &Model) -> ReasoningTransport {
        self.inner.reasoning_transport(model)
    }

    fn prompt_cache_ttl(&self, model: &Model) -> Option<Duration> {
        self.inner.prompt_cache_ttl(model)
    }
}

#[cfg(test)]
mod tests {
    use caudra_config::spaces::SpaceContext;
    use flume::Receiver;
    use test_case::test_case;

    use super::*;
    use crate::ThinkingConfig;
    use crate::model::Billing;
    use crate::provider_accounts::{
        ProviderAccountTier, RefusedProviderAccount, RoutedProviderAccount, SelectionMode,
    };

    const SLUG: &str = "anthropic";
    const SPEC: &str = "anthropic/claude-sonnet-4-5";
    const ORIGIN: &str = "http://127.0.0.1:8080";
    const THOUGHT: &str = "four";
    const ANSWER: &str = "hi";
    const TOOL_ID: &str = "call_1";
    const TOOL_NAME: &str = "read";
    const TOOL_INPUT: &str = r#"{"path":"a"}"#;
    const FAILURE: &str = "scripted failure";
    const EFFORT: &str = "high";
    const PURPOSE: &str = "title";
    const OVERLAPPING_ORIGIN: &str = "http://127.0.0.1:8081";
    const LOCAL_URL: &str = "http://127.0.0.1:11434/v1";
    const LOCAL_ORIGIN: &str = "http://127.0.0.1:11434";
    const USAGE: TokenUsage = TokenUsage {
        input: 10,
        output: 20,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 5,
    };

    #[derive(Clone, Copy)]
    enum Ending {
        Answer,
        Fail,
        Hang,
    }

    struct Scripted {
        events: Vec<ProviderEvent>,
        ending: Ending,
    }

    impl Provider for Scripted {
        fn stream_message<'a>(
            &'a self,
            _model: &'a Model,
            _messages: &'a [Message],
            _system: &'a str,
            _tools: &'a Value,
            event_tx: &'a Sender<ProviderEvent>,
            _opts: RequestOptions,
            _cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                for event in self.events.iter().cloned() {
                    event_tx.send(event)?;
                }
                match self.ending {
                    Ending::Answer => Ok(StreamResponse {
                        usage: USAGE,
                        ..StreamResponse::default()
                    }),
                    Ending::Fail => Err(AgentError::Config {
                        message: FAILURE.into(),
                    }),
                    Ending::Hang => future::pending().await,
                }
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    struct Run {
        timed: Timed,
        model: Model,
        sink: Sender<ResponseTiming>,
        samples: Receiver<ResponseTiming>,
        caller: Sender<ProviderEvent>,
        forwarded: Receiver<ProviderEvent>,
    }

    impl Run {
        fn new(events: Vec<ProviderEvent>, ending: Ending) -> Self {
            Self::at(ORIGIN, events, ending)
        }

        fn at(origin: &str, events: Vec<ProviderEvent>, ending: Ending) -> Self {
            let (sink, samples) = flume::unbounded();
            let (caller, forwarded) = flume::unbounded();
            Self {
                timed: Timed {
                    inner: Box::new(Scripted { events, ending }),
                    slug: SLUG.into(),
                    origin: OnceLock::from(Some(origin.to_owned())),
                },
                model: Model::from_spec(SPEC).unwrap(),
                sink,
                samples,
                caller,
                forwarded,
            }
        }

        fn stream(
            &self,
            opts: RequestOptions,
        ) -> BoxFuture<'_, Result<StreamResponse, AgentError>> {
            Box::pin(self.timed.stream_timed(
                Some(&self.sink),
                &self.model,
                &[],
                "",
                &Value::Null,
                &self.caller,
                RequestOptions {
                    space: Some(SpaceContext::detached()),
                    ..opts
                },
                None,
            ))
        }

        /// Streams a response that hangs until what it says first arrived.
        fn begin(&self) -> BoxFuture<'_, Result<StreamResponse, AgentError>> {
            let mut stream = self.stream(RequestOptions::default());
            smol::block_on(future::or(
                async {
                    self.forwarded.recv_async().await.unwrap();
                },
                async {
                    let _ = (&mut stream).await;
                },
            ));
            stream
        }

        fn finish(&self) -> ResponseTiming {
            let _ = smol::block_on(self.stream(RequestOptions::default()));
            self.sample()
        }

        fn sample(&self) -> ResponseTiming {
            let mut samples = self.samples.drain();
            let sample = samples.next().unwrap();
            assert!(samples.next().is_none());
            sample
        }
    }

    fn routed() -> ProviderEvent {
        ProviderEvent::ProviderAccountRouted {
            provider_account: RoutedProviderAccount {
                provider: SLUG.into(),
                name: SLUG.into(),
                billing: Billing::Api,
                mode: SelectionMode::Auto,
                left_percent: None,
                tightest_window: None,
                tier: ProviderAccountTier::Healthy,
                pool_size: 1,
            },
            switch: None,
        }
    }

    fn refused() -> ProviderEvent {
        ProviderEvent::ProviderAccountRefused(Box::new(RefusedProviderAccount {
            provider: SLUG.into(),
            name: SLUG.into(),
            hub_name: None,
            renewable: false,
        }))
    }

    fn text(text: &str) -> ProviderEvent {
        ProviderEvent::TextDelta { text: text.into() }
    }

    fn streamed_answer() -> Vec<ProviderEvent> {
        vec![
            routed(),
            ProviderEvent::ToolAliases { aliases: None },
            ProviderEvent::ResponseHead,
            ProviderEvent::PromptProgress {
                processed: 1,
                total: 2,
                cache: 0,
            },
            ProviderEvent::ThinkingDelta {
                text: THOUGHT.into(),
            },
            ProviderEvent::ThinkingBoundary,
            text(ANSWER),
            ProviderEvent::ToolUseStart {
                id: TOOL_ID.into(),
                name: TOOL_NAME.into(),
                source_ordinal: None,
            },
            ProviderEvent::ToolInputDelta {
                id: TOOL_ID.into(),
                delta: TOOL_INPUT.into(),
            },
            ProviderEvent::ToolInputReady {
                id: TOOL_ID.into(),
                name: TOOL_NAME.into(),
                input: Value::Null,
                invalid_input: None,
            },
        ]
    }

    fn resent() -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::ResponseHead,
            text(ANSWER),
            ProviderEvent::ResponseHead,
            text(ANSWER),
        ]
    }

    fn thinking_only() -> Vec<ProviderEvent> {
        vec![
            ProviderEvent::ResponseHead,
            ProviderEvent::ThinkingDelta {
                text: THOUGHT.into(),
            },
        ]
    }

    fn metadata_only() -> Vec<ProviderEvent> {
        vec![
            routed(),
            ProviderEvent::ToolAliases { aliases: None },
            ProviderEvent::ResponseHead,
        ]
    }

    struct Expected {
        outcome: TimingOutcome,
        content_events: u32,
        thinking_bytes: u64,
        visible_bytes: u64,
        heads: u32,
        prompt_progress: bool,
        first_event: bool,
        visible: bool,
        usage: Option<TokenUsage>,
    }

    const ANSWERED: Expected = Expected {
        outcome: TimingOutcome::Completed,
        content_events: 4,
        thinking_bytes: THOUGHT.len() as u64,
        visible_bytes: (ANSWER.len() + TOOL_NAME.len() + TOOL_INPUT.len()) as u64,
        heads: 1,
        prompt_progress: true,
        first_event: true,
        visible: true,
        usage: Some(USAGE),
    };

    #[test_case(streamed_answer(), Ending::Answer, ANSWERED ; "a_streamed_answer")]
    #[test_case(streamed_answer(), Ending::Fail, Expected { outcome: TimingOutcome::Errored, usage: None, ..ANSWERED } ; "an_answer_that_failed")]
    #[test_case(resent(), Ending::Answer, Expected { content_events: 2, thinking_bytes: 0, visible_bytes: 2 * ANSWER.len() as u64, heads: 2, prompt_progress: false, ..ANSWERED } ; "a_request_resent_inside_the_provider")]
    #[test_case(metadata_only(), Ending::Answer, Expected { content_events: 0, thinking_bytes: 0, visible_bytes: 0, prompt_progress: false, first_event: false, visible: false, ..ANSWERED } ; "routing_and_the_head_alone")]
    #[test_case(thinking_only(), Ending::Answer, Expected { content_events: 1, visible_bytes: 0, prompt_progress: false, visible: false, ..ANSWERED } ; "reasoning_alone")]
    #[test_case(vec![refused()], Ending::Fail, Expected { outcome: TimingOutcome::Errored, content_events: 0, thinking_bytes: 0, visible_bytes: 0, heads: 0, prompt_progress: false, first_event: false, visible: false, usage: None } ; "a_request_refused_before_any_answer")]
    fn a_response_is_timed_by_what_it_streamed(
        events: Vec<ProviderEvent>,
        ending: Ending,
        expected: Expected,
    ) {
        let timing = Run::new(events, ending).finish();

        assert_eq!(timing.outcome, expected.outcome);
        assert_eq!(timing.content_events, expected.content_events);
        assert_eq!(timing.thinking_bytes, expected.thinking_bytes);
        assert_eq!(timing.visible_bytes, expected.visible_bytes);
        assert_eq!(timing.heads, expected.heads);
        assert_eq!(timing.prompt_progress, expected.prompt_progress);
        assert_eq!(timing.head.is_some(), expected.heads > 0);
        assert_eq!(timing.first_event.is_some(), expected.first_event);
        assert_eq!(timing.first_content.is_some(), expected.content_events > 0);
        assert_eq!(timing.last_content.is_some(), expected.content_events > 0);
        assert_eq!(timing.first_visible.is_some(), expected.visible);
        assert_eq!(timing.usage, expected.usage);
    }

    #[test]
    fn offsets_follow_the_stream_in_order() {
        let timing = Run::new(streamed_answer(), Ending::Answer).finish();

        let head = timing.head.unwrap();
        let first_event = timing.first_event.unwrap();
        let first_content = timing.first_content.unwrap();
        let first_visible = timing.first_visible.unwrap();
        let last_content = timing.last_content.unwrap();
        assert!(head <= first_event);
        assert!(first_event <= first_content);
        assert!(first_content <= first_visible);
        assert!(first_visible <= last_content);
        assert!(last_content <= timing.done);
    }

    #[test]
    fn events_reach_the_caller_unchanged_and_in_order() {
        let run = Run::new(streamed_answer(), Ending::Answer);
        let _ = run.finish();

        let forwarded: Vec<_> = run
            .forwarded
            .drain()
            .map(|event| format!("{event:?}"))
            .collect();
        let scripted: Vec<_> = streamed_answer()
            .iter()
            .map(|event| format!("{event:?}"))
            .collect();
        assert_eq!(forwarded, scripted);
    }

    #[test]
    fn dropping_the_response_mid_stream_reports_a_cancel() {
        let run = Run::new(
            vec![ProviderEvent::ResponseHead, text(ANSWER)],
            Ending::Hang,
        );
        let stream = run.begin();

        assert!(run.samples.is_empty());
        drop(stream);

        let timing = run.sample();
        assert_eq!(timing.outcome, TimingOutcome::Cancelled);
        assert_eq!(timing.content_events, 1);
        assert_eq!(timing.usage, None);
    }

    #[test_case(ThinkingConfig::Off, None ; "thinking_off")]
    #[test_case(ThinkingConfig::Effort(EFFORT.into()), Some(EFFORT) ; "an_effort_level")]
    fn a_timing_names_the_request_it_measured(thinking: ThinkingConfig, effort: Option<&str>) {
        let run = Run::new(vec![text(ANSWER)], Ending::Answer);
        let opts = RequestOptions {
            thinking,
            purpose: Some(PURPOSE),
            ..RequestOptions::default()
        };
        smol::block_on(run.stream(opts)).unwrap();

        let timing = run.sample();
        assert_eq!(timing.effort.as_deref(), effort);
        assert_eq!(timing.purpose, Some(PURPOSE));
        assert_eq!(
            timing.endpoint,
            TimedEndpoint {
                provider: SLUG.into(),
                origin: Some(ORIGIN.into()),
                model: run.model.id.clone(),
                fast: false,
            }
        );
    }

    #[test_case("http://127.0.0.1:8080/v1", Some("http://127.0.0.1:8080") ; "a_local_server")]
    #[test_case("https://user:secret@proxy.example.test/api/v1?key=abc#top", Some("https://proxy.example.test") ; "credentials_path_and_query")]
    #[test_case("https://proxy.example.test:8443/", Some("https://proxy.example.test:8443") ; "a_custom_port")]
    #[test_case("http://LOCALHOST:80/v1", Some("http://localhost") ; "the_default_port")]
    #[test_case(" http://gpu-box:1234 ", Some("http://gpu-box:1234") ; "surrounding_whitespace")]
    #[test_case("not a url", None ; "not_a_url")]
    #[test_case("file:///tmp/socket", None ; "an_opaque_origin")]
    fn an_origin_keeps_only_scheme_host_and_port(base_url: &str, expected: Option<&str>) {
        assert_eq!(origin(base_url).as_deref(), expected);
    }

    #[test]
    fn overlapping_responses_count_each_other_in_flight() {
        let hanging = Run::at(OVERLAPPING_ORIGIN, vec![text(ANSWER)], Ending::Hang);
        let answering = Run::at(OVERLAPPING_ORIGIN, vec![text(ANSWER)], Ending::Answer);
        let first = hanging.begin();

        assert_eq!(answering.finish().in_flight, 2);
        drop(first);
        assert_eq!(hanging.sample().in_flight, 1);
        assert_eq!(answering.finish().in_flight, 1);
    }

    #[test_case("anthropic", None, &[], None ; "a_hosted_provider_at_its_own_address")]
    #[test_case("anthropic", None, &[("ANTHROPIC_BASE_URL", LOCAL_URL)], Some(LOCAL_ORIGIN) ; "a_hosted_provider_pointed_elsewhere")]
    #[test_case("anthropic", Some(LOCAL_URL), &[], Some(LOCAL_ORIGIN) ; "a_configured_base_url")]
    #[test_case("ollama", None, &[("OLLAMA_HOST", LOCAL_URL)], Some(LOCAL_ORIGIN) ; "a_local_server_from_its_host_variable")]
    #[test_case("aperture", None, &[("APERTURE_HOST", LOCAL_URL)], Some(LOCAL_ORIGIN) ; "a_gateway_from_its_host_variable")]
    fn an_endpoint_origin_follows_what_the_user_set(
        slug: &str,
        configured: Option<&str>,
        set: &[(&str, &str)],
        expected: Option<&str>,
    ) {
        let env = |name: &str| {
            set.iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| (*value).to_owned())
        };
        let base_url = base_url(slug, || configured.map(str::to_owned), env);
        assert_eq!(base_url.as_deref().and_then(origin).as_deref(), expected);
    }
}
