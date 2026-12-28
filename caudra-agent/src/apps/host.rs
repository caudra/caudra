//! What an app's tool reaches from an agent session: the system clock, the secrets of the app's
//! own space, requests through the installed transport under `[apps]`'s network policy, the
//! user's connections, decision engine and MCP servers, all within the limits of the space the
//! call runs in. A session's cancellation stops the call.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use caudra_apps::host::{NO_CONNECTIONS, NO_MCP, Operation};
use caudra_apps::{
    AppHost, ConnectionAnswer, ConnectionCall, DecisionCall, EmbeddingCall, EndpointFailure,
    FailureKind, HostFailure, HttpAnswer, McpAnswer, McpCall, McpFailure, ModelCall,
    OutboundRequest, Secret,
};
use caudra_config::global_env_value;
use caudra_config::spaces::SpaceContext;
use caudra_integrations::cutoff::Cutoff;
use caudra_integrations::transport::Method;
use caudra_storage::StateDir;
use futures_lite::future;
use serde_json::Value;
use smol::{Task, Timer};
use workcell_js_runtime::StopHandle;

use super::held::SpaceConnections;
use super::mcp::{self, McpPool};
use super::{AppTransport, Connections, decisions, embeddings, models, refused, settings};
use crate::cancel::CancelToken;
use crate::secrets::SessionSecrets;
use crate::secrets::scope::SpaceShellEnv;

pub const UNSET_SECRET: &str = "is not set: save it with request_secret, or in /secrets";
pub const NO_TRANSPORT: &str = "HTTP is unavailable in this process";
pub const CANCELLED: &str = "the call was cancelled";
pub const CONNECTION_TIMED_OUT: &str = "the connection call took longer than its timeout";
pub const UNKNOWN_OUTCOME: &str = "the request may already have reached the service";

/// Where an app's secrets come from, in the order a name is looked up.
#[derive(Clone, Default)]
pub struct SecretSources {
    /// Those of the session that calls the app, unless it works in another space than the app's.
    pub session: Option<SessionSecrets>,
    pub shell_env: SpaceShellEnv,
}

/// One call's host. Each call gets its own, and the session's cancellation stops the call
/// until the host is dropped.
pub struct AgentAppHost {
    /// Whose limits hold for the call, and which pays for it.
    space: SpaceContext,
    secrets: SecretSources,
    transport: Option<Arc<dyn AppTransport>>,
    allow_private_network: bool,
    connections: Option<Arc<SpaceConnections>>,
    /// Where the decision engine's service, log and spend live.
    state: Option<StateDir>,
    mcp: Option<Arc<McpPool>>,
    cancel: CancelToken,
    watcher: Mutex<Option<Task<()>>>,
}

impl AgentAppHost {
    pub fn new(
        space: SpaceContext,
        secrets: SecretSources,
        connections: Option<Arc<dyn Connections>>,
        cancel: CancelToken,
    ) -> Self {
        let settings = settings();
        Self {
            secrets,
            transport: settings.transport,
            allow_private_network: settings.config.allow_private_network,
            connections: connections
                .map(|saved| Arc::new(SpaceConnections::new(saved, space.clone()))),
            space,
            state: None,
            mcp: None,
            cancel,
            watcher: Mutex::default(),
        }
    }

    /// Answers `ctx.decisions` from the engine active for `state`, files the spend of `ctx.models`
    /// there, and answers `ctx.mcp` from its pool of the user's MCP servers; without it, every such
    /// call fails.
    pub fn serving_in(self, state: Option<StateDir>) -> Self {
        Self {
            mcp: state.as_ref().map(mcp::pool),
            state,
            ..self
        }
    }

    /// The space whose limits hold for the call.
    pub fn space(&self) -> &SpaceContext {
        &self.space
    }

    fn lookup(&self, name: &str) -> Option<String> {
        let session = self.secrets.session.as_ref().and_then(|secrets| {
            secrets
                .overlay(self.secrets.shell_env.space)
                .into_iter()
                .find(|(variable, _)| variable == name)
                .and_then(|(_, value)| value.into_string().ok())
        });
        session
            .or_else(|| self.secrets.shell_env.config.set.get(name).cloned())
            .or_else(|| global_env_value(name).ok().flatten())
            .filter(|value| !value.is_empty())
    }
}

impl AppHost for AgentAppHost {
    fn now_ms(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
    }

    fn secret(&self, name: &str) -> Result<Secret, HostFailure> {
        self.lookup(name)
            .map(Secret::new)
            .ok_or_else(|| HostFailure::new(FailureKind::Refused, format!("{name} {UNSET_SECRET}")))
    }

    fn send(&self, request: OutboundRequest) -> Result<HttpAnswer, HostFailure> {
        let Some(transport) = &self.transport else {
            return Err(HostFailure::new(FailureKind::Unavailable, NO_TRANSPORT));
        };
        self.space.check_url(&request.url).map_err(refused)?;
        let sending = transport.send(request, self.allow_private_network);
        let cancelled = async {
            self.cancel.cancelled().await;
            Err(HostFailure::new(FailureKind::Unavailable, CANCELLED))
        };
        smol::block_on(future::or(cancelled, sending))
    }

    /// The hub blocks for the whole call, so it runs on a thread of its own, which a timeout or
    /// a cancellation leaves to finish unheard. Either cuts the call off, so the hub sends
    /// nothing more, and a write it may have sent already fails as an unknown outcome.
    fn connection(&self, call: ConnectionCall) -> ConnectionAnswer {
        let Some(connections) = self.connections.clone() else {
            return ConnectionAnswer::failed(HostFailure::new(
                FailureKind::Unavailable,
                NO_CONNECTIONS,
            ));
        };
        let timeout = call.timeout;
        let writes = matches!(
            &call.operation,
            Operation::Request(request) if !matches!(request.method, Method::Get | Method::Head)
        );
        let cutoff = Arc::new(Cutoff::new(Instant::now() + timeout));
        let sending = Arc::clone(&cutoff);
        let calling = async { Ok(smol::unblock(move || connections.call(call, sending)).await) };
        let timed_out = async {
            Timer::after(timeout).await;
            HostFailure::new(FailureKind::Timeout, CONNECTION_TIMED_OUT)
        };
        let cancelled = async {
            self.cancel.cancelled().await;
            HostFailure::new(FailureKind::Unavailable, CANCELLED)
        };
        let gave_up = async { Err(future::or(cancelled, timed_out).await) };
        match smol::block_on(future::or(gave_up, calling)) {
            Ok(answer) => answer,
            Err(failure) if cutoff.cut() && writes => ConnectionAnswer::failed(HostFailure::new(
                FailureKind::UnknownOutcome,
                format!("{}: {UNKNOWN_OUTCOME}", failure.message),
            )),
            Err(failure) => ConnectionAnswer::failed(failure),
        }
    }

    /// Asks no permission: the app declared `decisions`, and the user approved that at publish.
    fn decide(&self, call: DecisionCall) -> Result<Value, EndpointFailure> {
        let state = self.state.as_ref().ok_or_else(decisions::stateless)?;
        decisions::decide(state, &self.space, call, &self.cancel)
    }

    /// Asks no permission: the app declared `models`, and the user approved that at publish.
    fn structured(&self, call: ModelCall) -> Result<Value, HostFailure> {
        let state = self
            .state
            .as_ref()
            .ok_or_else(|| HostFailure::new(FailureKind::Unavailable, models::NO_STATE))?;
        models::structured(state, &self.space, call, &self.cancel)
    }

    /// Asks no permission: the app declared `embeddings`, and the user approved that at publish.
    fn embed(&self, call: EmbeddingCall) -> Result<Value, EndpointFailure> {
        let state = self.state.as_ref().ok_or_else(embeddings::stateless)?;
        embeddings::embed(state, &self.space, call, &self.cancel)
    }

    /// Asks no permission: the user granted the tools at publish or bind.
    fn mcp(&self, call: McpCall) -> Result<McpAnswer, McpFailure> {
        let pool = self
            .mcp
            .as_ref()
            .ok_or_else(|| HostFailure::new(FailureKind::Unavailable, NO_MCP))?;
        pool.call(&self.space, call, &self.cancel)
    }

    fn watch(&self, stop: StopHandle) {
        let cancel = self.cancel.clone();
        let watcher = smol::spawn(async move {
            cancel.cancelled().await;
            stop.stop();
        });
        *self.watcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(watcher);
    }
}

#[cfg(test)]
mod tests {
    use std::future::ready;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;
    use std::time::Duration;

    use caudra_apps::Method as AppMethod;
    use caudra_apps::bindings::Available;
    use caudra_apps::host::MAX_HTTP_TIMEOUT;
    use caudra_integrations::api::ApiRequest;
    use caudra_integrations::transport::MAX_JSON_BYTES;
    use caudra_storage::id::{SessionId, SpaceId};
    use caudra_storage::secrets::save_remembered_secret;
    use caudra_storage::spaces::GENERAL;
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::apps::{Connections, Sending};
    use crate::secrets::SecretVaults;

    const NAME: &str = "CAUDRA_TEST_APP_HOST_TOKEN";
    const CONFIGURED: &str = "from-shell-env";
    const OPEN_SITE: &str = "https://open.example.com/";
    const BLOCKED_SITE: &str = "https://blocked.example.com/";
    const OK: u16 = 200;

    fn host(set: &[(&str, &str)]) -> AgentAppHost {
        let mut secrets = SecretSources::default();
        for (name, value) in set {
            let set = &mut secrets.shell_env.config.set;
            set.insert((*name).to_owned(), (*value).to_owned());
        }
        AgentAppHost::new(SpaceContext::detached(), secrets, None, CancelToken::none())
    }

    #[test]
    fn a_secret_comes_from_the_shell_environment_config() {
        assert_eq!(
            host(&[(NAME, CONFIGURED)]).lookup(NAME).as_deref(),
            Some(CONFIGURED)
        );
    }

    #[test_case(GENERAL => true; "in_general")]
    #[test_case(SpaceId::generate() => false; "elsewhere")]
    fn what_the_session_remembered_in_general_reaches_its_apps(space: SpaceId) -> bool {
        let temp = TempDir::new().unwrap();
        let state = StateDir::from_path(temp.path().to_path_buf());
        let vault = SecretVaults::for_session(&state, SessionId::generate());
        save_remembered_secret(&state, NAME, CONFIGURED).unwrap();
        vault.note_remembered(NAME);
        let secrets = SecretSources {
            session: Some(vault),
            shell_env: SpaceShellEnv {
                space,
                ..SpaceShellEnv::default()
            },
        };
        let host = AgentAppHost::new(SpaceContext::detached(), secrets, None, CancelToken::none());

        host.secret(NAME).is_ok()
    }

    #[test]
    fn an_unset_secret_is_refused_by_name() {
        let failure = host(&[]).secret(NAME).unwrap_err();
        assert_eq!(failure.kind, FailureKind::Refused);
        assert_eq!(failure.message, format!("{NAME} {UNSET_SECRET}"));
    }

    /// Claims a send first when `claims`, says it was reached, waits for the test to release it,
    /// then reports whether it could still claim one.
    struct Held {
        claims: bool,
        reached: Sender<()>,
        release: Mutex<Receiver<()>>,
        claimed_after: Sender<bool>,
    }

    fn saved() -> Vec<Available> {
        vec![Available {
            id: NAME.to_owned(),
            service: String::new(),
            label: String::new(),
            identity: String::new(),
        }]
    }

    impl Connections for Held {
        fn available(&self) -> Result<Vec<Available>, String> {
            Ok(saved())
        }

        fn call(&self, _call: ConnectionCall, cutoff: Arc<Cutoff>) -> ConnectionAnswer {
            if self.claims {
                cutoff.claim().unwrap();
            }
            self.reached.send(()).unwrap();
            self.release.lock().unwrap().recv().unwrap();
            self.claimed_after.send(cutoff.claim().is_ok()).unwrap();
            ConnectionAnswer::failed(HostFailure::new(FailureKind::Transport, CANCELLED))
        }
    }

    fn request(method: Method) -> ConnectionCall {
        ConnectionCall {
            connection: NAME.to_owned(),
            identity: String::new(),
            operation: Operation::Request(ApiRequest {
                method,
                path: NAME.to_owned(),
                query: Vec::new(),
                headers: Vec::new(),
                body: None,
                max_body: MAX_JSON_BYTES,
            }),
            timeout: MAX_HTTP_TIMEOUT,
            follows_redirects: true,
        }
    }

    #[test_case(Method::Post, true, FailureKind::UnknownOutcome; "a_write_that_may_have_gone_out")]
    #[test_case(Method::Post, false, FailureKind::Unavailable; "a_write_not_yet_sent")]
    #[test_case(Method::Get, true, FailureKind::Unavailable; "a_read")]
    fn a_cancelled_connection_call_sends_nothing_more(
        method: Method,
        claims: bool,
        kind: FailureKind,
    ) {
        let (reached, arrived) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let (claimed_after, claims_after) = mpsc::channel();
        let held: Arc<dyn Connections> = Arc::new(Held {
            claims,
            reached,
            release: Mutex::new(released),
            claimed_after,
        });
        let (trigger, cancel) = CancelToken::new();
        let space = SpaceContext::detached();
        let host = AgentAppHost::new(space, SecretSources::default(), Some(held), cancel);

        let answer = thread::scope(|scope| {
            let calling = scope.spawn(|| host.connection(request(method)));
            arrived.recv().unwrap();
            trigger.cancel();
            calling.join().unwrap()
        });
        release.send(()).unwrap();

        assert_eq!(answer.reply.err().map(|failure| failure.kind), Some(kind));
        assert_eq!(
            claims_after.recv_timeout(Duration::from_secs(60)),
            Ok(false)
        );
    }

    /// Answers every request, and has a connection nothing may call.
    struct Outside;

    impl AppTransport for Outside {
        fn send(&self, _request: OutboundRequest, _allow_private_network: bool) -> Sending {
            Box::pin(ready(Ok(HttpAnswer {
                status: OK,
                headers: Vec::new(),
                body: Vec::new(),
                truncated: false,
            })))
        }
    }

    impl Connections for Outside {
        fn available(&self) -> Result<Vec<Available>, String> {
            Ok(saved())
        }

        fn call(&self, _call: ConnectionCall, _cutoff: Arc<Cutoff>) -> ConnectionAnswer {
            unreachable!("the space blocks it")
        }
    }

    fn held_to(limits: Value) -> AgentAppHost {
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached().with_limits(NAME, limits).unwrap();
        let saved = Some(Arc::new(Outside) as Arc<dyn Connections>);
        AgentAppHost {
            transport: Some(Arc::new(Outside)),
            ..AgentAppHost::new(space, SecretSources::default(), saved, CancelToken::none())
        }
    }

    #[test_case(OPEN_SITE, true; "an_open_one")]
    #[test_case(BLOCKED_SITE, false; "a_blocked_one")]
    fn a_request_goes_only_to_a_website_of_the_space(url: &str, sent: bool) {
        let host = held_to(json!({"websites": {"except": ["blocked.example.com"]}}));
        let answer = host.send(OutboundRequest {
            method: AppMethod::Get,
            url: url.parse().unwrap(),
            headers: Vec::new(),
            body: None,
            timeout: MAX_HTTP_TIMEOUT,
            max_response_bytes: MAX_JSON_BYTES,
        });
        assert_eq!(answer.is_ok(), sent, "{answer:?}");
    }

    #[test]
    fn a_connection_the_space_blocks_is_not_called() {
        let host = held_to(json!({"connections": {"only": ["github:*"]}}));
        let answer = host.connection(request(Method::Get));
        assert_eq!(
            answer.reply.err().map(|failure| failure.kind),
            Some(FailureKind::Refused)
        );
    }
}
