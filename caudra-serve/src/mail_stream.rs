//! What programs outside every session read of the hub's mail: the events
//! in `mail_events`, through subscriptions the owner opens for subscribe
//! tokens. `GET /mail/stream` sends a subscription's events after the
//! acknowledgement stored for it, never after a `Last-Event-ID`, and
//! `POST /mail/subscriptions/{id}/ack` moves that acknowledgement under
//! the stream's generation. A new stream raises the generation, which ends
//! the one before it. So does the deletion of the space its token reads.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get};
use axum::{Extension, Json};
use caudra_agent::peers::parse_handle_address;
use caudra_agent::peers::topics::{pattern_matches, validate_patterns};
use caudra_storage::agents::{AgentError, AgentRegistry, Resolution};
use caudra_storage::id::{AgentId, MailTokenId, SpaceId, SubscriptionId};
use caudra_storage::mail_events::{
    EventKind, MAX_FILTER_BYTES, MailEvent, MailEventError, MailEvents, Position, Pruned,
    Subscription,
};
use caudra_storage::mail_ingress::{IngressToken, IngressTokens, ScopeKind};
use caudra_storage::spaces::{GENERAL, scoped};
use futures_util::stream::{self, StreamExt};
use http::StatusCode;
use http::header::CONNECTION;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::lifetime::Lifetime;
use crate::link::now_ms;
use crate::mail_ingress::{MailError, MailIngress, OUT_OF_SCOPE, service};
use crate::routes::AppState;

pub(crate) const STREAM_PATH: &str = "/mail/stream";
pub(crate) const ACK_PATH: &str = "/mail/subscriptions/{id}/ack";
pub(crate) const SUBSCRIPTIONS_PATH: &str = "/api/mail/tokens/{id}/subscriptions";
pub(crate) const SUBSCRIPTION_PATH: &str = "/api/mail/tokens/{id}/subscriptions/{subscription}";
/// Events a stream sends past the acknowledged one before it waits for an ack.
pub const MAX_UNACKED: usize = 256;
/// Streams open at once across every subscription.
pub(crate) const MAX_EVENT_STREAMS: usize = 64;
const MAX_FILTER_ENTRIES: usize = 64;
const POLL_EVERY: Duration = Duration::from_millis(500);
/// Storage reads in a row that may fail, each retried after [`POLL_EVERY`],
/// before a stream ends; its client resumes after its stored ack.
const MAX_FAILED_READS: usize = 3;
const SWEEP_EVERY: Duration = Duration::from_secs(10 * 60);
const KEEP_ALIVE_EVERY: Duration = Duration::from_secs(15);
/// A stream ends at this age, and its program opens another.
const MAX_STREAM_AGE: Duration = Duration::from_secs(60 * 60);
const CLOSE: &str = "close";
pub(crate) const SUBSCRIBED_EVENT: &str = "subscribed";
pub(crate) const CHECKPOINT_EVENT: &str = "checkpoint";
pub(crate) const CURSOR_EXPIRED_EVENT: &str = "cursor_expired";
pub(crate) const SUPERSEDED_EVENT: &str = "superseded";
pub(crate) const INVALID_FILTER: &str = "invalid_filter";
pub(crate) const NOT_SUBSCRIBE_TOKEN: &str = "not_subscribe_token";
pub(crate) const TOO_MANY_SUBSCRIPTIONS: &str = "too_many_subscriptions";
pub(crate) const SUBSCRIPTION_NOT_FOUND: &str = "subscription_not_found";
pub(crate) const STALE_GENERATION: &str = "stale_generation";
pub(crate) const ACK_BEYOND_LOG: &str = "ack_beyond_log";
const TOO_MANY_STREAMS: &str = "too_many_streams";

/// Which events a subscription's stream sends. An empty list matches all:
/// `kinds` narrows by kind, and `topics` (patterns) and `agents` (messaging
/// names or agent ids) together narrow by where an event belongs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubscriptionFilter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<EventKind>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub topics: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub agents: Vec<String>,
}

impl SubscriptionFilter {
    fn validated(self) -> Result<String, MailError> {
        let invalid = || MailError::bad(INVALID_FILTER);
        if self.kinds.len() > MAX_FILTER_ENTRIES
            || self.agents.len() > MAX_FILTER_ENTRIES
            || validate_patterns(&self.topics).is_err()
            || self.agents.iter().any(|agent| {
                agent.parse::<AgentId>().is_err() && parse_handle_address(agent).is_err()
            })
        {
            return Err(invalid());
        }
        let text = serde_json::to_string(&self).map_err(|_| invalid())?;
        if text.len() > MAX_FILTER_BYTES {
            return Err(invalid());
        }
        Ok(text)
    }

    fn wants(&self, event: &MailEvent, agents: &HashSet<AgentId>) -> bool {
        let event = &event.event;
        let placed = self.topics.is_empty() && self.agents.is_empty()
            || event.topic.as_deref().is_some_and(|topic| {
                self.topics
                    .iter()
                    .any(|pattern| pattern_matches(pattern, topic))
            })
            || event.agent.is_some_and(|agent| agents.contains(&agent));
        placed && (self.kinds.is_empty() || self.kinds.contains(&event.kind))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscriptionView {
    pub id: SubscriptionId,
    pub token: MailTokenId,
    pub filter: SubscriptionFilter,
    pub acked_seq: u64,
    pub generation: u64,
    pub created_ms: u64,
    pub last_seen_ms: u64,
}

impl SubscriptionView {
    fn of(subscription: Subscription) -> Result<Self, MailError> {
        Ok(Self {
            id: subscription.id,
            token: subscription.token,
            filter: serde_json::from_str(&subscription.filter).map_err(MailError::internal)?,
            acked_seq: subscription.acked_seq,
            generation: subscription.generation,
            created_ms: subscription.created_ms,
            last_seen_ms: subscription.last_seen_ms,
        })
    }
}

/// A cumulative acknowledgement of every event up to `seq`, from the
/// stream holding `generation`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    pub seq: u64,
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Acked {
    pub acked_seq: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StreamQuery {
    subscription: SubscriptionId,
}

/// The owner's subscription routes, behind the device credential.
pub(crate) fn owner_routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route(SUBSCRIPTIONS_PATH, get(list).post(create))
        .route(SUBSCRIPTION_PATH, delete(remove))
}

/// The subscribe token's routes, behind the ingress credential.
pub(crate) fn token_routes() -> axum::Router<Arc<AppState>> {
    axum::Router::new()
        .route(STREAM_PATH, get(stream))
        .route(ACK_PATH, axum::routing::post(ack))
}

impl MailIngress {
    async fn events<T: Send + 'static>(
        &self,
        action: impl FnOnce(&mut MailEvents) -> Result<T, MailEventError> + Send + 'static,
    ) -> Result<T, MailError> {
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            let mut events = MailEvents::open(&state)?;
            action(&mut events)
        })
        .await
        .map_err(MailError::internal)?
        .map_err(refused)
    }

    /// Expires the queued mail past its expiry, prunes what the router keeps
    /// past retention, the ingress tokens' replay records and the mail
    /// events, as of `now_ms`.
    pub(crate) async fn sweep(&self, now_ms: u64) -> Result<Pruned, MailError> {
        let router = self.router.clone();
        let state = self.state.clone();
        tokio::task::spawn_blocking(move || {
            router.sweep(now_ms);
            if let Err(error) = IngressTokens::open(&state).and_then(|tokens| tokens.prune(now_ms))
            {
                warn!(%error, "ingress replay records not pruned");
            }
            MailEvents::open(&state)?.prune(now_ms)
        })
        .await
        .map_err(MailError::internal)?
        .map_err(refused)
    }

    /// Sweeps every [`SWEEP_EVERY`] until `stop`.
    pub(crate) async fn sweep_until(self: Arc<Self>, stop: CancellationToken) {
        let mut ticks = time::interval(SWEEP_EVERY);
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                _ = ticks.tick() => {}
            }
            match self.sweep(now_ms()).await {
                Ok(pruned) if pruned.removed > 0 => {
                    debug!(
                        removed = pruned.removed,
                        floor = pruned.floor,
                        "pruned mail events"
                    );
                }
                Ok(_) => {}
                Err(error) => warn!(?error, "mail not swept"),
            }
        }
    }
}

fn refused(error: MailEventError) -> MailError {
    match error {
        MailEventError::Session(error) => MailError::internal(error),
        MailEventError::Invalid(_) => MailError::bad(INVALID_FILTER),
        MailEventError::NotSubscribeToken => {
            MailError::new(StatusCode::CONFLICT, NOT_SUBSCRIBE_TOKEN)
        }
        MailEventError::TooManySubscriptions => {
            MailError::new(StatusCode::CONFLICT, TOO_MANY_SUBSCRIPTIONS)
        }
        MailEventError::UnknownSubscription => {
            MailError::new(StatusCode::NOT_FOUND, SUBSCRIPTION_NOT_FOUND)
        }
        MailEventError::StaleGeneration { .. } => {
            MailError::new(StatusCode::CONFLICT, STALE_GENERATION)
        }
        MailEventError::AckBeyondLog { .. } => MailError::bad(ACK_BEYOND_LOG),
    }
}

async fn list(
    State(state): State<Arc<AppState>>,
    Path(token): Path<MailTokenId>,
) -> Result<Json<Vec<SubscriptionView>>, MailError> {
    let subscriptions = service(&state)?
        .events(move |events| events.subscriptions(&token))
        .await?;
    Ok(Json(
        subscriptions
            .into_iter()
            .map(SubscriptionView::of)
            .collect::<Result<_, _>>()?,
    ))
}

async fn create(
    State(state): State<Arc<AppState>>,
    Path(token): Path<MailTokenId>,
    body: Bytes,
) -> Result<impl IntoResponse, MailError> {
    let filter = serde_json::from_slice::<SubscriptionFilter>(&body)
        .map_err(|_| MailError::bad(INVALID_FILTER))?
        .validated()?;
    let subscription = service(&state)?
        .events(move |events| events.subscribe(&token, &filter, now_ms()))
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(SubscriptionView::of(subscription)?),
    ))
}

async fn remove(
    State(state): State<Arc<AppState>>,
    Path((token, id)): Path<(MailTokenId, SubscriptionId)>,
) -> Result<StatusCode, MailError> {
    let removed = service(&state)?
        .events(move |events| events.unsubscribe(&id, &token))
        .await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(MailError::new(
            StatusCode::NOT_FOUND,
            SUBSCRIPTION_NOT_FOUND,
        ))
    }
}

/// Refuses a token that may only send.
fn subscriber(token: &IngressToken) -> Result<(), MailError> {
    if token.scopes.kind == ScopeKind::Subscribe {
        Ok(())
    } else {
        Err(MailError::new(StatusCode::FORBIDDEN, OUT_OF_SCOPE))
    }
}

async fn ack(
    State(state): State<Arc<AppState>>,
    Extension(token): Extension<IngressToken>,
    Path(id): Path<SubscriptionId>,
    Json(ack): Json<Ack>,
) -> Result<Json<Acked>, MailError> {
    subscriber(&token)?;
    let acked_seq = service(&state)?
        .events(move |events| events.ack(&id, &token.id, ack.generation, ack.seq, now_ms()))
        .await?;
    Ok(Json(Acked { acked_seq }))
}

/// `GET /mail/stream?subscription=<id>`: a `subscribed` event, then the
/// subscription's events after its stored acknowledgement, each under its
/// sequence number as the event id. It ends with `superseded` once another
/// stream takes the subscription or the token's space is deleted, with
/// `cursor_expired` once retention dropped events it had not sent, and
/// silently once the token or the subscription is gone.
async fn stream(
    State(state): State<Arc<AppState>>,
    Extension(token): Extension<IngressToken>,
    Extension(lifetime): Extension<Lifetime>,
    Query(query): Query<StreamQuery>,
) -> Result<Response, MailError> {
    subscriber(&token)?;
    let mail = service(&state)?;
    let slot = Arc::clone(&mail.event_streams)
        .try_acquire_owned()
        .map_err(|_| MailError::new(StatusCode::TOO_MANY_REQUESTS, TOO_MANY_STREAMS))?;
    let id = query.subscription;
    let space = token.scopes.space.unwrap_or(GENERAL);
    let token = token.id;
    let subscription = mail
        .events(move |events| events.take_over(&id, &token, now_ms()))
        .await?;
    let filter: SubscriptionFilter =
        serde_json::from_str(&subscription.filter).map_err(MailError::internal)?;
    let agents = resolved(&mail, space, filter.agents.clone()).await?;
    let mut reader = Reader {
        space,
        mail,
        id,
        token,
        generation: subscription.generation,
        filter,
        agents,
        window: Window::after(subscription.acked_seq),
        ready: VecDeque::new(),
        ended: false,
        failed_reads: 0,
    };
    reader.ready.push_back(
        Event::default().event(SUBSCRIBED_EVENT).data(
            json!({
                "subscription": id,
                "generation": subscription.generation,
                "acked_seq": subscription.acked_seq,
            })
            .to_string(),
        ),
    );
    let held = (slot, lifetime.hold_open());
    let events = stream::unfold((reader, held), |(mut reader, held)| async move {
        let event = reader.next().await?;
        Some((Ok::<_, Infallible>(event), (reader, held)))
    })
    .take_until(state.stop.clone().cancelled_owned())
    .take_until(time::sleep(MAX_STREAM_AGE));
    let events = Sse::new(events).keep_alive(KeepAlive::new().interval(KEEP_ALIVE_EVERY));
    Ok(([(CONNECTION, CLOSE)], events).into_response())
}

/// The agents `names` give, by messaging name or id, as they stand now.
async fn resolved(
    mail: &MailIngress,
    space: SpaceId,
    names: Vec<String>,
) -> Result<HashSet<AgentId>, MailError> {
    if names.is_empty() {
        return Ok(HashSet::new());
    }
    let state = mail.state.clone();
    tokio::task::spawn_blocking(move || {
        let registry = AgentRegistry::open(&state)?;
        let mut agents = HashSet::new();
        for name in names {
            if let Ok(agent) = name.parse::<AgentId>() {
                agents.insert(agent);
            } else if let Ok(handle) = parse_handle_address(&name)
                && let Resolution::Agent { agent, .. } =
                    registry.resolve(&scoped(space, &handle), None)?
            {
                agents.insert(agent.id);
            }
        }
        Ok::<_, AgentError>(agents)
    })
    .await
    .map_err(MailError::internal)?
    .map_err(MailError::internal)
}

/// What a stream sent past the acknowledged event: at most [`MAX_UNACKED`].
#[derive(Debug)]
struct Window {
    /// The newest event the stream read, sent or skipped.
    read: u64,
    unacked: VecDeque<u64>,
}

impl Window {
    fn after(acked_seq: u64) -> Self {
        Self {
            read: acked_seq,
            unacked: VecDeque::new(),
        }
    }

    /// How many more events may go once everything up to `acked_seq` is
    /// acknowledged.
    fn room(&mut self, acked_seq: u64) -> usize {
        while self.unacked.front().is_some_and(|seq| *seq <= acked_seq) {
            self.unacked.pop_front();
        }
        MAX_UNACKED - self.unacked.len()
    }

    fn sent(&mut self, seq: u64) {
        self.unacked.push_back(seq);
        self.read = seq;
    }
}

struct Reader {
    space: SpaceId,
    mail: Arc<MailIngress>,
    id: SubscriptionId,
    token: MailTokenId,
    generation: u64,
    filter: SubscriptionFilter,
    agents: HashSet<AgentId>,
    window: Window,
    ready: VecDeque<Event>,
    ended: bool,
    failed_reads: usize,
}

impl Reader {
    async fn next(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(event);
            }
            if self.ended {
                return None;
            }
            match self.read().await {
                Ok(()) => self.failed_reads = 0,
                Err(error) if self.failed_reads < MAX_FAILED_READS => {
                    self.failed_reads += 1;
                    warn!(?error, subscription = %self.id, attempt = self.failed_reads, "mail event stream read failed, retrying");
                }
                Err(error) => {
                    warn!(?error, subscription = %self.id, "mail event stream ended");
                    return None;
                }
            }
            if self.ready.is_empty() && !self.ended {
                time::sleep(POLL_EVERY).await;
            }
        }
    }

    /// Reads where the subscription stands and the events that follow what
    /// the stream read, as far as the window allows.
    async fn read(&mut self) -> Result<(), MailError> {
        let (id, token) = (self.id, self.token);
        let position = self
            .mail
            .events(move |events| events.position(&id, &token))
            .await?;
        let Some(position) = position else {
            self.ended = true;
            return Ok(());
        };
        if let Some(last) = self.last_word(&position) {
            self.ready.push_back(last);
            self.ended = true;
            return Ok(());
        }
        let room = self.window.room(position.acked_seq);
        if room == 0 {
            return Ok(());
        }
        let after = self.window.read;
        let space = self.space;
        let (last, page) = self
            .mail
            .events(move |events| events.after_in(space, after, room))
            .await?;
        let Some(last) = last else {
            return Ok(());
        };
        for event in page {
            if self.filter.wants(&event, &self.agents) {
                self.window.sent(event.seq);
                self.ready.push_back(self.told(event));
            }
        }
        if self.window.read != last {
            self.window.sent(last);
            self.ready.push_back(
                Event::default()
                    .id(last.to_string())
                    .event(CHECKPOINT_EVENT)
                    .data(json!({"seq": last, "generation": self.generation}).to_string()),
            );
        }
        Ok(())
    }

    /// The event that ends the stream, if it must end.
    fn last_word(&self, position: &Position) -> Option<Event> {
        if position.generation != self.generation {
            return Some(
                Event::default()
                    .event(SUPERSEDED_EVENT)
                    .data(json!({"generation": position.generation}).to_string()),
            );
        }
        position.expired_after(self.window.read).then(|| {
            Event::default().event(CURSOR_EXPIRED_EVENT).data(
                json!({
                    "acked_seq": position.acked_seq,
                    "floor": position.floor,
                    "generation": position.generation,
                })
                .to_string(),
            )
        })
    }

    fn told(&self, logged: MailEvent) -> Event {
        let event = logged.event;
        let body = serde_json::from_str(&event.body).unwrap_or(Value::String(event.body));
        Event::default()
            .id(logged.seq.to_string())
            .event(event.kind.as_str())
            .data(
                json!({
                    "seq": logged.seq,
                    "kind": event.kind,
                    "generation": self.generation,
                    "created_ms": event.created_ms,
                    "topic": event.topic,
                    "agent": event.agent,
                    "commission": event.commission,
                    "chain": event.chain_id,
                    "body": body,
                })
                .to_string(),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::iter;
    use std::time::Duration;

    use caudra_storage::mail_events::{EventKind, MailEvents, NewMailEvent};
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{GENERAL, scoped};
    use http::header::HeaderName;
    use http::{Method, StatusCode};
    use reqwest::Response as HttpReply;
    use serde_json::{Value, json};
    use test_case::test_case;
    use tokio::time;

    use super::{
        ACK_BEYOND_LOG, ACK_PATH, CHECKPOINT_EVENT, CURSOR_EXPIRED_EVENT, INVALID_FILTER,
        MAX_UNACKED, NOT_SUBSCRIBE_TOKEN, STALE_GENERATION, STREAM_PATH, SUBSCRIBED_EVENT,
        SUBSCRIPTION_NOT_FOUND, SUBSCRIPTION_PATH, SUBSCRIPTIONS_PATH, SUPERSEDED_EVENT,
        SubscriptionView, TOO_MANY_SUBSCRIPTIONS,
    };
    use crate::link::now_ms;
    use crate::mail_ingress::{OUT_OF_SCOPE, PUBLISH_PATH};
    use crate::mail_tokens::{CreatedToken, TOKEN_PATH, TOKENS_PATH};
    use crate::test_server::{Reply, TestServer};

    const WAIT: Duration = Duration::from_secs(20);
    const EVENT_FIELD: &str = "event: ";
    const DATA_FIELD: &str = "data: ";
    const ID_FIELD: &str = "id: ";
    const EVENT_END: &str = "\n\n";
    const LAST_EVENT_ID: HeaderName = HeaderName::from_static("last-event-id");
    const TOPIC: &str = "ci.completed";
    const PATTERN: &str = "ci.*";
    const LABEL: &str = "watcher";
    const HEIR: &str = "heir";
    const NEVER_TOLD: &str = "the stream never told the event";
    const MAX_SUBSCRIPTIONS: usize = 4;
    const BACKLOG: usize = MAX_UNACKED + 44;

    fn create_token(server: &TestServer, subscribe: bool) -> CreatedToken {
        let scopes = if subscribe {
            json!({"kind": "subscribe"})
        } else {
            json!({"topics": [PATTERN]})
        };
        scoped_token(server, scopes)
    }

    fn scoped_token(server: &TestServer, scopes: Value) -> CreatedToken {
        let reply = server.send(Method::POST, TOKENS_PATH, |request| {
            request
                .bearer_auth(server.device_token())
                .json(&json!({"label": LABEL, "scopes": scopes}))
        });
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    fn subscriptions_path(token: &CreatedToken) -> String {
        SUBSCRIPTIONS_PATH.replace("{id}", &token.token.id.to_string())
    }

    fn try_subscribe(server: &TestServer, token: &CreatedToken, filter: &Value) -> Reply {
        server.send(Method::POST, &subscriptions_path(token), |request| {
            request.bearer_auth(server.device_token()).json(filter)
        })
    }

    fn subscribe(server: &TestServer, token: &CreatedToken, filter: Value) -> SubscriptionView {
        let reply = try_subscribe(server, token, &filter);
        assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
        serde_json::from_str(&reply.body).unwrap()
    }

    /// Appends `count` topic events, answering their sequence numbers.
    fn publish(server: &TestServer, count: usize) -> Vec<u64> {
        publish_on(server, TOPIC, count)
    }

    fn publish_on(server: &TestServer, topic: &str, count: usize) -> Vec<u64> {
        let events = MailEvents::open(&server.state_dir).unwrap();
        (0..count)
            .map(|index| {
                events
                    .append(&NewMailEvent {
                        kind: EventKind::Topic,
                        topic: Some(topic.to_owned()),
                        agent: None,
                        commission: None,
                        chain_id: None,
                        body: json!({"index": index}).to_string(),
                        created_ms: now_ms(),
                    })
                    .unwrap()
            })
            .collect()
    }

    fn ack(
        server: &TestServer,
        token: &CreatedToken,
        subscription: &SubscriptionView,
        seq: u64,
        generation: u64,
    ) -> Reply {
        server.send_without_origin(
            Method::POST,
            &ACK_PATH.replace("{id}", &subscription.id.to_string()),
            |request| {
                request
                    .bearer_auth(token.secret.expose())
                    .json(&json!({"seq": seq, "generation": generation}))
            },
        )
    }

    fn refused(reply: Reply, status: StatusCode, reason: &str) {
        assert_eq!(reply.status, status, "{}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap()["reason"],
            reason
        );
    }

    fn stream_path(subscription: &SubscriptionView) -> String {
        format!("{STREAM_PATH}?subscription={}", subscription.id)
    }

    /// One told event: its name, its id, and its data.
    #[derive(Debug)]
    struct Told {
        name: String,
        id: Option<u64>,
        data: Value,
    }

    /// One `GET /mail/stream`, read event by event.
    struct Stream {
        reply: HttpReply,
        read: String,
    }

    impl Stream {
        fn open(
            server: &TestServer,
            token: &CreatedToken,
            subscription: &SubscriptionView,
            last_event_id: Option<u64>,
        ) -> Self {
            let mut request = server
                .request(Method::GET, &stream_path(subscription))
                .bearer_auth(token.secret.expose());
            if let Some(id) = last_event_id {
                request = request.header(LAST_EVENT_ID, id.to_string());
            }
            let reply = server.block_on(async { request.send().await }).unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            let mut stream = Self {
                reply,
                read: String::new(),
            };
            assert_eq!(
                stream.next(server).expect(NEVER_TOLD).name,
                SUBSCRIBED_EVENT
            );
            stream
        }

        /// The next event, or `None` once the stream ends.
        fn next(&mut self, server: &TestServer) -> Option<Told> {
            server.block_on(async {
                time::timeout(WAIT, async {
                    loop {
                        while let Some(end) = self.read.find(EVENT_END) {
                            let event: String = self.read.drain(..end + EVENT_END.len()).collect();
                            let field = |prefix: &str| {
                                event.lines().find_map(|line| line.strip_prefix(prefix))
                            };
                            if let Some(name) = field(EVENT_FIELD) {
                                return Some(Told {
                                    name: name.to_owned(),
                                    id: field(ID_FIELD).map(|id| id.parse().unwrap()),
                                    data: serde_json::from_str(field(DATA_FIELD).unwrap()).unwrap(),
                                });
                            }
                        }
                        let chunk = self.reply.chunk().await.unwrap()?;
                        self.read.push_str(&String::from_utf8_lossy(&chunk));
                    }
                })
                .await
                .expect(NEVER_TOLD)
            })
        }

        /// The sequence numbers of the next `count` events.
        fn seqs(&mut self, server: &TestServer, count: usize) -> Vec<u64> {
            (0..count)
                .map(|_| self.next(server).expect(NEVER_TOLD).id.expect(NEVER_TOLD))
                .collect()
        }
    }

    #[test_case(None; "without_last_event_id")]
    #[test_case(Some(2); "last_event_id_is_never_an_ack")]
    fn a_stream_resumes_after_the_stored_ack(last_event_id: Option<usize>) {
        let server = TestServer::start();
        let token = create_token(&server, true);
        let subscription = subscribe(&server, &token, json!({}));
        let seqs = publish(&server, 3);
        let mut first = Stream::open(&server, &token, &subscription, None);
        assert_eq!(first.seqs(&server, seqs.len()), seqs);
        let reply = ack(
            &server,
            &token,
            &subscription,
            seqs[0],
            subscription.generation + 1,
        );
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        drop(first);
        let mut second = Stream::open(
            &server,
            &token,
            &subscription,
            last_event_id.map(|index| seqs[index]),
        );
        assert_eq!(second.seqs(&server, 2), seqs[1..]);
    }

    #[test]
    fn a_new_stream_supersedes_the_one_before() {
        let server = TestServer::start();
        let token = create_token(&server, true);
        let subscription = subscribe(&server, &token, json!({}));
        let seqs = publish(&server, 1);
        let mut first = Stream::open(&server, &token, &subscription, None);
        assert_eq!(first.seqs(&server, 1), seqs);
        let _second = Stream::open(&server, &token, &subscription, None);
        let ended = first.next(&server).expect(NEVER_TOLD);
        assert_eq!(ended.name, SUPERSEDED_EVENT);
        assert_eq!(ended.data["generation"], subscription.generation + 2);
        assert!(first.next(&server).is_none());
        refused(
            ack(
                &server,
                &token,
                &subscription,
                seqs[0],
                subscription.generation + 1,
            ),
            StatusCode::CONFLICT,
            STALE_GENERATION,
        );
        let reply = ack(
            &server,
            &token,
            &subscription,
            seqs[0],
            subscription.generation + 2,
        );
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(
            serde_json::from_str::<Value>(&reply.body).unwrap()["acked_seq"],
            seqs[0]
        );
        refused(
            ack(
                &server,
                &token,
                &subscription,
                seqs[0] + 1,
                subscription.generation + 2,
            ),
            StatusCode::BAD_REQUEST,
            ACK_BEYOND_LOG,
        );
    }

    #[test]
    fn a_stream_holds_back_past_the_unacked_window() {
        let server = TestServer::start();
        let token = create_token(&server, true);
        let subscription = subscribe(&server, &token, json!({}));
        let seqs = publish(&server, BACKLOG);
        let generation = subscription.generation + 1;
        let mut stream = Stream::open(&server, &token, &subscription, None);
        assert_eq!(stream.seqs(&server, MAX_UNACKED), seqs[..MAX_UNACKED]);
        let reply = ack(&server, &token, &subscription, seqs[0], generation);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        assert_eq!(stream.seqs(&server, 1), seqs[MAX_UNACKED..=MAX_UNACKED]);
        let reply = server.send(
            Method::DELETE,
            &SUBSCRIPTION_PATH
                .replace("{id}", &token.token.id.to_string())
                .replace("{subscription}", &subscription.id.to_string()),
            |request| request.bearer_auth(server.device_token()),
        );
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert!(stream.next(&server).is_none());
    }

    #[test]
    fn subscription_streams_only_tell_their_tokens_space_even_with_no_filter() {
        let server = TestServer::start();
        let db = SessionDatabase::open_state(&server.state_dir).unwrap();
        let spaces = db.spaces();
        let space = spaces.made(LABEL);
        spaces.changed(space, |space| space.parent = Some(GENERAL));
        let private = scoped_token(&server, json!({"kind": "subscribe", "space": space}));
        let general = create_token(&server, true);
        let first = subscribe(&server, &private, json!({}));
        let second = subscribe(&server, &general, json!({}));
        let public_seq = publish(&server, 1)[0];
        let private_seq = publish_on(&server, &scoped(space, TOPIC), 1)[0];
        let mut private_stream = Stream::open(&server, &private, &first, None);
        let told = private_stream.next(&server).expect(NEVER_TOLD);
        assert_eq!(told.id, Some(private_seq));
        assert_eq!(told.data["topic"], TOPIC);
        let mut general_stream = Stream::open(&server, &general, &second, None);
        assert_eq!(general_stream.seqs(&server, 1), [public_seq]);
        let checkpoint = general_stream.next(&server).expect(NEVER_TOLD);
        assert_eq!(checkpoint.name, CHECKPOINT_EVENT);
        assert_eq!(checkpoint.id, Some(private_seq));
    }

    #[test]
    fn deleting_the_space_of_a_token_sends_its_stream_to_the_one_that_takes_over() {
        let server = TestServer::start();
        let db = SessionDatabase::open_state(&server.state_dir).unwrap();
        let spaces = db.spaces();
        let [doomed, heir] = [LABEL, HEIR].map(|name| spaces.made(name));
        let token = scoped_token(&server, json!({"kind": "subscribe", "space": doomed}));
        let subscription = subscribe(&server, &token, json!({}));
        let mut before = Stream::open(&server, &token, &subscription, None);

        spaces.delete(doomed, heir, LABEL).unwrap();
        let seq = publish_on(&server, &scoped(heir, TOPIC), 1)[0];

        let ended = iter::from_fn(|| before.next(&server)).last();
        assert_eq!(ended.expect(NEVER_TOLD).name, SUPERSEDED_EVENT);
        let mut after = Stream::open(&server, &token, &subscription, None);
        let told = after.next(&server).expect(NEVER_TOLD);
        assert_eq!((told.id, &told.data["topic"]), (Some(seq), &json!(TOPIC)));
    }

    #[test]
    fn events_the_filter_skips_end_in_a_checkpoint() {
        let server = TestServer::start();
        let token = create_token(&server, true);
        let subscription = subscribe(&server, &token, json!({"kinds": ["held"]}));
        let seqs = publish(&server, 2);
        let mut stream = Stream::open(&server, &token, &subscription, None);
        let told = stream.next(&server).expect(NEVER_TOLD);
        assert_eq!(told.name, CHECKPOINT_EVENT);
        assert_eq!(told.id, seqs.last().copied());
        let reply = ack(
            &server,
            &token,
            &subscription,
            seqs[1],
            subscription.generation + 1,
        );
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    }

    #[test]
    fn a_stream_past_pruned_events_ends_with_cursor_expired() {
        let server = TestServer::start();
        let token = create_token(&server, true);
        let subscription = subscribe(&server, &token, json!({}));
        let seqs = publish(&server, 3);
        let pruned = MailEvents::open(&server.state_dir)
            .unwrap()
            .prune_to(now_ms(), 1)
            .unwrap();
        assert_eq!(pruned.floor, seqs[2]);
        let mut stream = Stream::open(&server, &token, &subscription, None);
        let ended = stream.next(&server).expect(NEVER_TOLD);
        assert_eq!(ended.name, CURSOR_EXPIRED_EVENT);
        assert_eq!(ended.data["floor"], seqs[2]);
        assert_eq!(ended.data["acked_seq"], subscription.acked_seq);
        assert!(stream.next(&server).is_none());
    }

    #[test]
    fn revoking_the_token_ends_its_stream() {
        let server = TestServer::start();
        let token = create_token(&server, true);
        let subscription = subscribe(&server, &token, json!({}));
        let mut stream = Stream::open(&server, &token, &subscription, None);
        let reply = server.send(
            Method::DELETE,
            &TOKEN_PATH.replace("{id}", &token.token.id.to_string()),
            |request| request.bearer_auth(server.device_token()),
        );
        assert_eq!(reply.status, StatusCode::NO_CONTENT, "{}", reply.body);
        assert!(stream.next(&server).is_none());
    }

    #[test]
    fn scopes_keep_sending_and_subscribing_apart() {
        let server = TestServer::start();
        let subscriber = create_token(&server, true);
        let sender = create_token(&server, false);
        let subscription = subscribe(&server, &subscriber, json!({}));
        let publication =
            json!({"topic": TOPIC, "text": LABEL, "request_id": LABEL, "timestamp_ms": now_ms()});
        refused(
            server.send_without_origin(Method::POST, PUBLISH_PATH, |request| {
                request
                    .bearer_auth(subscriber.secret.expose())
                    .json(&publication)
            }),
            StatusCode::FORBIDDEN,
            OUT_OF_SCOPE,
        );
        refused(
            server.send_without_origin(Method::GET, &stream_path(&subscription), |request| {
                request.bearer_auth(sender.secret.expose())
            }),
            StatusCode::FORBIDDEN,
            OUT_OF_SCOPE,
        );
        refused(
            ack(
                &server,
                &sender,
                &subscription,
                subscription.acked_seq,
                subscription.generation,
            ),
            StatusCode::FORBIDDEN,
            OUT_OF_SCOPE,
        );
        refused(
            try_subscribe(&server, &sender, &json!({})),
            StatusCode::CONFLICT,
            NOT_SUBSCRIBE_TOKEN,
        );
    }

    #[test]
    fn a_token_holds_at_most_four_subscriptions() {
        let server = TestServer::start();
        let token = create_token(&server, true);
        for _ in 0..MAX_SUBSCRIPTIONS {
            subscribe(&server, &token, json!({}));
        }
        refused(
            try_subscribe(&server, &token, &json!({})),
            StatusCode::CONFLICT,
            TOO_MANY_SUBSCRIPTIONS,
        );
        let reply = server.send(Method::GET, &subscriptions_path(&token), |request| {
            request.bearer_auth(server.device_token())
        });
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let listed: Vec<SubscriptionView> = serde_json::from_str(&reply.body).unwrap();
        assert_eq!(listed.len(), MAX_SUBSCRIPTIONS);
    }

    #[test_case(json!({"kinds": ["unknown"]}); "unknown_kind")]
    #[test_case(json!({"topics": ["ci..x"]}); "bad_pattern")]
    #[test_case(json!({"agents": ["not a name"]}); "bad_agent")]
    #[test_case(json!({"since": 1}); "unknown_field")]
    fn invalid_filters_are_refused(filter: Value) {
        let server = TestServer::start();
        let token = create_token(&server, true);
        refused(
            try_subscribe(&server, &token, &filter),
            StatusCode::BAD_REQUEST,
            INVALID_FILTER,
        );
    }

    #[test]
    fn an_unknown_subscription_is_not_found() {
        let server = TestServer::start();
        let token = create_token(&server, true);
        let subscription = subscribe(&server, &token, json!({}));
        let other = create_token(&server, true);
        refused(
            server.send_without_origin(Method::GET, &stream_path(&subscription), |request| {
                request.bearer_auth(other.secret.expose())
            }),
            StatusCode::NOT_FOUND,
            SUBSCRIPTION_NOT_FOUND,
        );
    }
}
