//! What an app's tool reaches from an agent session: the system clock, the secrets the session's
//! shell commands receive, requests through the installed transport under `[apps]`'s network
//! policy, the user's connections, decision engine and MCP servers. A session's cancellation
//! stops the call.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use caudra_apps::host::{NO_CONNECTIONS, NO_MCP, Operation};
use caudra_apps::{
    AppHost, ConnectionAnswer, ConnectionCall, DecisionCall, EmbeddingCall, EndpointFailure,
    FailureKind, HostFailure, HttpAnswer, McpAnswer, McpCall, McpFailure, ModelCall,
    OutboundRequest, Secret,
};
use caudra_config::global_env_value;
use caudra_config::shell_env::ShellEnvConfig;
use caudra_integrations::cutoff::Cutoff;
use caudra_integrations::transport::Method;
use caudra_storage::StateDir;
use futures_lite::future;
use serde_json::Value;
use smol::{Task, Timer};
use workcell_js_runtime::StopHandle;

use super::mcp::{self, McpPool};
use super::{AppTransport, Connections, decisions, embeddings, models, settings};
use crate::cancel::CancelToken;
use crate::secrets::SessionSecrets;

pub const UNSET_SECRET: &str = "is not set: save it with request_secret, or in /secrets";
pub const NO_TRANSPORT: &str = "HTTP is unavailable in this process";
pub const CANCELLED: &str = "the call was cancelled";
pub const CONNECTION_TIMED_OUT: &str = "the connection call took longer than its timeout";
pub const UNKNOWN_OUTCOME: &str = "the request may already have reached the service";

/// Where a session's secrets come from, in the order a name is looked up.
#[derive(Clone, Default)]
pub struct SecretSources {
    pub session: Option<SessionSecrets>,
    pub shell_env: ShellEnvConfig,
}

/// One call's host. Each call gets its own, and the session's cancellation stops the call
/// until the host is dropped.
pub struct AgentAppHost {
    secrets: SecretSources,
    transport: Option<Arc<dyn AppTransport>>,
    allow_private_network: bool,
    connections: Option<Arc<dyn Connections>>,
    /// Where the decision engine's service, log and spend live.
    state: Option<StateDir>,
    mcp: Option<Arc<McpPool>>,
    cancel: CancelToken,
    watcher: Mutex<Option<Task<()>>>,
}

impl AgentAppHost {
    pub fn new(
        secrets: SecretSources,
        connections: Option<Arc<dyn Connections>>,
        cancel: CancelToken,
    ) -> Self {
        let settings = settings();
        Self {
            secrets,
            transport: settings.transport,
            allow_private_network: settings.config.allow_private_network,
            connections,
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

    fn lookup(&self, name: &str) -> Option<String> {
        let session = self.secrets.session.as_ref().and_then(|secrets| {
            secrets
                .overlay()
                .into_iter()
                .find(|(variable, _)| variable == name)
                .and_then(|(_, value)| value.into_string().ok())
        });
        session
            .or_else(|| self.secrets.shell_env.set.get(name).cloned())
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
        decisions::decide(state, call, &self.cancel)
    }

    /// Asks no permission: the app declared `models`, and the user approved that at publish.
    fn structured(&self, call: ModelCall) -> Result<Value, HostFailure> {
        let state = self
            .state
            .as_ref()
            .ok_or_else(|| HostFailure::new(FailureKind::Unavailable, models::NO_STATE))?;
        models::structured(state, call, &self.cancel)
    }

    /// Asks no permission: the app declared `embeddings`, and the user approved that at publish.
    fn embed(&self, call: EmbeddingCall) -> Result<Value, EndpointFailure> {
        let state = self.state.as_ref().ok_or_else(embeddings::stateless)?;
        embeddings::embed(state, call, &self.cancel)
    }

    /// Asks no permission: the user granted the tools at publish or bind.
    fn mcp(&self, call: McpCall) -> Result<McpAnswer, McpFailure> {
        let pool = self
            .mcp
            .as_ref()
            .ok_or_else(|| HostFailure::new(FailureKind::Unavailable, NO_MCP))?;
        pool.call(call, &self.cancel)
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
    use std::collections::BTreeMap;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::thread;
    use std::time::Duration;

    use caudra_apps::bindings::Available;
    use caudra_apps::host::MAX_HTTP_TIMEOUT;
    use caudra_integrations::api::ApiRequest;
    use caudra_integrations::transport::MAX_JSON_BYTES;
    use test_case::test_case;

    use super::*;
    use crate::apps::Connections;

    const NAME: &str = "CAUDRA_TEST_APP_HOST_TOKEN";
    const CONFIGURED: &str = "from-shell-env";

    fn host(set: &[(&str, &str)]) -> AgentAppHost {
        let shell_env = ShellEnvConfig {
            set: set
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            ..ShellEnvConfig::default()
        };
        AgentAppHost::new(
            SecretSources {
                session: None,
                shell_env,
            },
            None,
            CancelToken::none(),
        )
    }

    #[test]
    fn a_secret_comes_from_the_shell_environment_config() {
        assert_eq!(
            host(&[(NAME, CONFIGURED)]).lookup(NAME).as_deref(),
            Some(CONFIGURED)
        );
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

    impl Connections for Held {
        fn available(&self) -> Result<Vec<Available>, String> {
            Ok(Vec::new())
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
        let host = AgentAppHost::new(SecretSources::default(), Some(held), cancel);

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
}
