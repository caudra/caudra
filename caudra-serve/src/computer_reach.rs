//! How a session reaches computers. `caudra serve` answers the calls of the sessions it hosts in
//! process, and sends a call naming a linked machine to that machine over its link. A `caudra
//! node` answers its sessions in process, unless a `caudra serve` holds its state directory and
//! answers them. Any other process reaches the computers of the `caudra serve` of its state
//! directory over its socket, else those of its `caudra node`. Sessions off Linux reach none.

#[cfg(target_os = "linux")]
use std::fmt::Display;
#[cfg(target_os = "linux")]
use std::future::{self, Future};
#[cfg(target_os = "linux")]
use std::sync::Weak;
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use axum::body::{Body, to_bytes};
#[cfg(target_os = "linux")]
use axum::extract::Request;
#[cfg(target_os = "linux")]
use axum::response::Response;
#[cfg(target_os = "linux")]
use caudra_agent::tools::native::computer;
#[cfg(target_os = "linux")]
use caudra_agent::tools::native::computer::wire::AGENT_PATH;
use caudra_agent::tools::native::computer::wire::{AgentCall, AgentReply};
use caudra_agent::tools::native::computer::{Answer, ComputerReach};
use caudra_storage::StateDir;
#[cfg(target_os = "linux")]
use http::header::CONTENT_TYPE;
#[cfg(target_os = "linux")]
use http::{HeaderValue, Method, StatusCode, Uri};
#[cfg(target_os = "linux")]
use tokio::runtime::Handle;
#[cfg(target_os = "linux")]
use tokio::sync::oneshot;
#[cfg(target_os = "linux")]
use tokio::time;
use tokio_util::sync::CancellationToken;
#[cfg(target_os = "linux")]
use tokio_util::task::AbortOnDropHandle;

#[cfg(target_os = "linux")]
use crate::ServeError;
#[cfg(target_os = "linux")]
use crate::access::{Action, Requester, Resource};
#[cfg(target_os = "linux")]
use crate::auth::Principal;
#[cfg(target_os = "linux")]
use crate::client::{Client, Endpoint, MAX_AGENT_REPLY_BYTES};
#[cfg(target_os = "linux")]
use crate::computers::{CALL_TIMEOUT, reply};
#[cfg(target_os = "linux")]
use crate::instance::{ServeRecord, ServiceHost, read_record, record_path, service_host};
#[cfg(target_os = "linux")]
use crate::lifetime::Lifetime;
#[cfg(target_os = "linux")]
use crate::link::Selection;
#[cfg(target_os = "linux")]
use crate::node::{Caller, NodeState, Nodes, SELF_NODE};
#[cfg(target_os = "linux")]
use crate::node_instance::{NodeRecord, read_node_record};
#[cfg(target_os = "linux")]
use crate::routes::{self, AppState};

#[cfg(target_os = "linux")]
const STOPPING: &str = "the server is stopping";
#[cfg(target_os = "linux")]
const NOT_SERVING: &str = "computer is unavailable: no `caudra serve` is running for this state directory. Start it with `caudra serve`, which runs the computers.";
#[cfg(target_os = "linux")]
const UNREACHABLE: &str = "could not reach `caudra serve`";
#[cfg(target_os = "linux")]
const NODE_UNREACHABLE: &str = "could not reach `caudra node`";
#[cfg(target_os = "linux")]
pub(crate) const LINKED_UNREACHABLE: &str = "could not reach the computers of linked machine";
#[cfg(target_os = "linux")]
const CALL_LOST: &str = "the computer call ended without an answer";
#[cfg(target_os = "linux")]
const UNREADABLE: &str = "the linked machine's answer could not be read";
#[cfg(target_os = "linux")]
const OWN_MACHINE_ONLY: &str = "computer reaches only this machine's computers from here, so leave out `node`: a `caudra serve` that links machines reaches theirs";
#[cfg(target_os = "linux")]
const INVALID_NODE: &str = "node must be the id of a linked machine";
#[cfg(target_os = "linux")]
const JSON: &str = "application/json";
/// The longest id of a linked machine a call may name.
#[cfg(target_os = "linux")]
const MAX_NODE_ID_BYTES: usize = 128;
/// The bytes besides ASCII letters and digits that a node id holds.
#[cfg(target_os = "linux")]
const NODE_ID_PUNCTUATION: &[u8] = b"-_";
/// How long what the server's record said answers [`ComputerReach::unavailable`] before a
/// thread reads it again.
#[cfg(target_os = "linux")]
const RECORD_FRESH: Duration = Duration::from_secs(2);
#[cfg(not(target_os = "linux"))]
const NOT_LINUX: &str = "computer is unavailable: computers run only on Linux";

/// The reach a `caudra node` installed, and what stops that node.
static KEPT: Mutex<Option<(CancellationToken, Arc<dyn ComputerReach>)>> = Mutex::new(None);

/// The sessions this process hosts reach its own computers in process, on its runtime.
#[cfg(target_os = "linux")]
#[derive(Clone)]
struct InProcess {
    node: Weak<NodeState>,
    runtime: Handle,
}

#[cfg(target_os = "linux")]
impl InProcess {
    /// What `answering` answers on the runtime, which stops once the caller drops the answer.
    fn spawned(&self, answering: impl Future<Output = AgentReply> + Send + 'static) -> Answer {
        let answering = AbortOnDropHandle::new(self.runtime.spawn(answering));
        Box::pin(async move {
            answering
                .await
                .unwrap_or_else(|_| AgentReply::Error(STOPPING.to_owned()))
        })
    }
}

#[cfg(target_os = "linux")]
impl ComputerReach for InProcess {
    /// The answer to `call`, which stops reading a command's output when the caller drops it.
    fn call(&self, call: AgentCall) -> Answer {
        let node = self.node.upgrade();
        self.spawned(async move {
            match node {
                Some(node) => reply(&node, call).await,
                None => AgentReply::Error(STOPPING.to_owned()),
            }
        })
    }

    fn unavailable(&self) -> Option<String> {
        match self.node.strong_count() {
            0 => Some(STOPPING.to_owned()),
            _ => None,
        }
    }
}

/// The sessions `caudra serve` hosts: its own computers in process, and a linked machine's over
/// that machine's link, as the command line reaches them through the server.
#[cfg(target_os = "linux")]
struct OnHub {
    here: InProcess,
    app: Weak<AppState>,
}

#[cfg(target_os = "linux")]
impl ComputerReach for OnHub {
    fn call(&self, mut call: AgentCall) -> Answer {
        let node = match named_node(&call) {
            Ok(None) => return self.here.call(call),
            Ok(Some(node)) => node.to_owned(),
            Err(refusal) => return answered(refusal),
        };
        call.node = None;
        let app = self.app.upgrade();
        self.here.spawned(async move {
            match app {
                Some(app) => forwarded(&app.nodes, &node, call).await,
                None => AgentReply::Error(STOPPING.to_owned()),
            }
        })
    }

    fn unavailable(&self) -> Option<String> {
        self.here.unavailable()
    }
}

/// The sessions a `caudra node` hosts: its own computers, in process unless the `caudra serve`
/// of its state directory runs them.
#[cfg(target_os = "linux")]
struct OnNode {
    here: InProcess,
    state_dir: StateDir,
}

#[cfg(target_os = "linux")]
impl ComputerReach for OnNode {
    fn call(&self, call: AgentCall) -> Answer {
        if let Err(refusal) = own_machine(&call) {
            return answered(refusal);
        }
        let (here, state_dir) = (self.here.clone(), self.state_dir.clone());
        let (mut routed, route) = oneshot::channel();
        thread::spawn(move || {
            let decided = match service_host(&state_dir, true) {
                ServiceHost::Serve => Err(over_socket(
                    &state_dir,
                    ServiceHost::Serve,
                    &call,
                    routed.closed(),
                )),
                ServiceHost::Here | ServiceHost::Node => Ok(call),
            };
            let _ = routed.send(decided);
        });
        Box::pin(async move {
            match route.await {
                Ok(Ok(call)) => here.call(call).await,
                Ok(Err(reply)) => reply,
                Err(_) => AgentReply::Error(CALL_LOST.to_owned()),
            }
        })
    }

    fn unavailable(&self) -> Option<String> {
        self.here.unavailable()
    }
}

/// A terminal's sessions reach the computers of the `caudra serve` of `state_dir`, else those of
/// its `caudra node`. The records are read on threads of their own, never on the async worker
/// that asks whether computers are reachable.
#[cfg(target_os = "linux")]
struct OverSocket {
    state_dir: StateDir,
    known: Arc<Mutex<Known>>,
}

/// What the records last said.
#[cfg(target_os = "linux")]
struct Known {
    unavailable: Option<String>,
    read_at: Instant,
    reading: bool,
}

#[cfg(target_os = "linux")]
impl OverSocket {
    fn new(state_dir: StateDir) -> Self {
        let known = Known {
            unavailable: published(&state_dir, host_of(&state_dir)).err(),
            read_at: Instant::now(),
            reading: false,
        };
        Self {
            state_dir,
            known: Arc::new(Mutex::new(known)),
        }
    }
}

#[cfg(target_os = "linux")]
fn note(known: &Mutex<Known>, unavailable: Option<String>) {
    let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
    known.unavailable = unavailable;
    known.read_at = Instant::now();
    known.reading = false;
}

#[cfg(target_os = "linux")]
impl ComputerReach for OverSocket {
    /// The answer to `call`, whose request the thread making it drops once the caller dropped
    /// the answer.
    fn call(&self, call: AgentCall) -> Answer {
        let state_dir = self.state_dir.clone();
        let known = Arc::clone(&self.known);
        let (mut answered, answer) = oneshot::channel();
        thread::spawn(move || {
            let host = host_of(&state_dir);
            note(&known, published(&state_dir, host).err());
            let reply = over_socket(&state_dir, host, &call, answered.closed());
            let _ = answered.send(reply);
        });
        Box::pin(async move {
            answer
                .await
                .unwrap_or_else(|_| AgentReply::Error(CALL_LOST.to_owned()))
        })
    }

    /// What the records said when last read, which a thread reads again once that is stale.
    fn unavailable(&self) -> Option<String> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.read_at.elapsed() >= RECORD_FRESH && !known.reading {
            known.reading = true;
            let state_dir = self.state_dir.clone();
            let rereading = Arc::clone(&self.known);
            thread::spawn(move || {
                let host = host_of(&state_dir);
                note(&rereading, published(&state_dir, host).err());
            });
        }
        known.unavailable.clone()
    }
}

/// The process that runs the computers of `state_dir`: its `caudra serve`, else its `caudra
/// node`, and its `caudra serve` when neither runs, which is the one to start.
#[cfg(target_os = "linux")]
fn host_of(state_dir: &StateDir) -> ServiceHost {
    match service_host(state_dir, false) {
        ServiceHost::Here => ServiceHost::Serve,
        host => host,
    }
}

/// The record of the process `host` names.
#[cfg(target_os = "linux")]
enum Published {
    Serve(ServeRecord),
    Node(NodeRecord),
}

#[cfg(target_os = "linux")]
fn published(state_dir: &StateDir, host: ServiceHost) -> Result<Published, String> {
    let (read, absent, unreachable) = match host {
        ServiceHost::Node => (
            read_node_record(state_dir).map(|record| record.map(Published::Node)),
            NODE_UNREACHABLE,
            NODE_UNREACHABLE,
        ),
        ServiceHost::Serve | ServiceHost::Here => (
            read_record(&record_path(state_dir)).map(|record| record.map(Published::Serve)),
            NOT_SERVING,
            UNREACHABLE,
        ),
    };
    match read {
        Ok(Some(record)) => Ok(record),
        Ok(None) => Err(absent.to_owned()),
        Err(error) => Err(format!("{unreachable}: {error}")),
    }
}

/// Sends `call` to the process `host` names over its socket. A `caudra node` reaches only its
/// own machine's computers, and a `caudra serve` the linked machine the call names too.
#[cfg(target_os = "linux")]
fn over_socket(
    state_dir: &StateDir,
    host: ServiceHost,
    call: &AgentCall,
    cancelled: impl Future<Output = ()>,
) -> AgentReply {
    let node = match named_node(call) {
        Ok(node) => node,
        Err(refusal) => return refusal,
    };
    let call = AgentCall {
        node: None,
        ..call.clone()
    };
    let asked = published(state_dir, host).and_then(|record| match record {
        Published::Serve(record) => ask(
            &record,
            node.unwrap_or(SELF_NODE),
            &call,
            cancelled,
            UNREACHABLE,
        ),
        Published::Node(_) if node.is_some() => Ok(AgentReply::Error(OWN_MACHINE_ONLY.to_owned())),
        Published::Node(record) => ask(&record, SELF_NODE, &call, cancelled, NODE_UNREACHABLE),
    });
    asked.unwrap_or_else(AgentReply::Error)
}

#[cfg(target_os = "linux")]
fn ask(
    record: &impl Endpoint,
    node: &str,
    call: &AgentCall,
    cancelled: impl Future<Output = ()>,
    unreachable: &str,
) -> Result<AgentReply, String> {
    Client::new()
        .and_then(|client| {
            client.agent_call(
                record,
                node,
                AGENT_PATH,
                call,
                call.session.as_deref(),
                CALL_TIMEOUT,
                cancelled,
            )
        })
        .map_err(|error: ServeError| format!("{unreachable}: {error}"))
}

/// The linked machine `call` names, `None` for the one the call reaches first.
#[cfg(target_os = "linux")]
fn named_node(call: &AgentCall) -> Result<Option<&str>, AgentReply> {
    match call.node.as_deref() {
        None | Some(SELF_NODE) => Ok(None),
        Some(node)
            if node.len() <= MAX_NODE_ID_BYTES
                && !node.is_empty()
                && node.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || NODE_ID_PUNCTUATION.contains(&byte)
                }) =>
        {
            Ok(Some(node))
        }
        Some(_) => Err(AgentReply::Error(INVALID_NODE.to_owned())),
    }
}

/// Refuses a call that names another machine than this one.
#[cfg(target_os = "linux")]
fn own_machine(call: &AgentCall) -> Result<(), AgentReply> {
    match named_node(call)? {
        None => Ok(()),
        Some(_) => Err(AgentReply::Error(OWN_MACHINE_ONLY.to_owned())),
    }
}

#[cfg(target_os = "linux")]
fn answered(reply: AgentReply) -> Answer {
    Box::pin(future::ready(reply))
}

/// Sends `call` to the computers of linked machine `node`, as the command line would through
/// this server: the node takes it from the hub, acting for its command line.
#[cfg(target_os = "linux")]
pub(crate) async fn forwarded(nodes: &Nodes, node: &str, call: AgentCall) -> AgentReply {
    let unreached =
        |why: &dyn Display| AgentReply::Error(format!("{LINKED_UNREACHABLE} {node}: {why}"));
    let Some(selection) = Selection::default().for_http(AGENT_PATH, true) else {
        return unreached(&INVALID_NODE);
    };
    let resource = Resource::Routes(selection.service);
    let reached = match routes::reach(
        nodes,
        node,
        &selection,
        Some(Requester::Cli),
        resource,
        Action::Change,
    )
    .await
    {
        Ok(reached) => reached,
        Err(refusal) => return refused(node, *refusal).await,
    };
    let body = match serde_json::to_vec(&call) {
        Ok(body) => body,
        Err(error) => return unreached(&error),
    };
    let mut request = Request::new(Body::from(body));
    *request.method_mut() = Method::POST;
    *request.uri_mut() = Uri::from_static(AGENT_PATH);
    request
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(JSON));
    request.extensions_mut().insert(Caller {
        principal: Some(Principal::Cli),
        same_origin: true,
        session: call
            .session
            .as_deref()
            .and_then(|session| session.parse().ok()),
    });
    request
        .extensions_mut()
        .insert(Lifetime::starting_now(CALL_TIMEOUT));
    match time::timeout(CALL_TIMEOUT, reached.http(request)).await {
        Ok(response) if response.status() == StatusCode::OK => {
            match to_bytes(response.into_body(), MAX_AGENT_REPLY_BYTES).await {
                Ok(body) => serde_json::from_slice(&body)
                    .unwrap_or_else(|_| AgentReply::Error(UNREADABLE.to_owned())),
                Err(error) => unreached(&error),
            }
        }
        Ok(response) => refused(node, response).await,
        Err(elapsed) => unreached(&elapsed),
    }
}

/// Why linked machine `node` or the hub refused a call, as `response` says it.
#[cfg(target_os = "linux")]
async fn refused(node: &str, response: Response) -> AgentReply {
    let status = response.status();
    let said = to_bytes(response.into_body(), MAX_AGENT_REPLY_BYTES)
        .await
        .map(|body| String::from_utf8_lossy(&body).trim().to_owned())
        .unwrap_or_default();
    AgentReply::Error(format!("{LINKED_UNREACHABLE} {node}: {status} {said}"))
}

/// Makes this server's computers the ones the sessions this process hosts reach, and linked
/// machines' the ones their calls name, through the server `app`.
#[cfg(target_os = "linux")]
pub(crate) fn serve_sessions(
    node: &Arc<NodeState>,
    app: &Arc<AppState>,
    runtime: Handle,
) -> Arc<dyn ComputerReach> {
    let reach: Arc<dyn ComputerReach> = Arc::new(OnHub {
        here: InProcess {
            node: Arc::downgrade(node),
            runtime,
        },
        app: Arc::downgrade(app),
    });
    computer::install(Arc::clone(&reach));
    reach
}

/// Makes the computers of the `caudra node` that `node` serves the ones its sessions reach until
/// `stop`, through a settings reload too.
#[cfg(target_os = "linux")]
pub(crate) fn serve_linked_sessions(
    node: &Arc<NodeState>,
    runtime: Handle,
    stop: CancellationToken,
) {
    keep(
        Arc::new(OnNode {
            here: InProcess {
                node: Arc::downgrade(node),
                runtime,
            },
            state_dir: node.state_dir.clone(),
        }),
        stop,
    );
}

/// Keeps `reach` as the one [`computer_reach`] answers until `stop`, and installs it.
#[cfg(target_os = "linux")]
fn keep(reach: Arc<dyn ComputerReach>, stop: CancellationToken) {
    *KEPT.lock().unwrap_or_else(PoisonError::into_inner) = Some((stop, Arc::clone(&reach)));
    computer::install(reach);
}

/// How this process's sessions reach computers: as the `caudra node` it runs decides while that
/// node lives, else over the socket of the `caudra serve` or `caudra node` of `state_dir`.
pub fn computer_reach(state_dir: StateDir) -> Arc<dyn ComputerReach> {
    let kept = KEPT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(stop, _)| !stop.is_cancelled())
        .map(|(_, reach)| Arc::clone(reach));
    kept.unwrap_or_else(|| over_socket_reach(state_dir))
}

#[cfg(target_os = "linux")]
fn over_socket_reach(state_dir: StateDir) -> Arc<dyn ComputerReach> {
    Arc::new(OverSocket::new(state_dir))
}

#[cfg(not(target_os = "linux"))]
fn over_socket_reach(_: StateDir) -> Arc<dyn ComputerReach> {
    Arc::new(Unavailable(NOT_LINUX))
}

/// Answers every call with why none can succeed.
#[cfg(not(target_os = "linux"))]
struct Unavailable(&'static str);

#[cfg(not(target_os = "linux"))]
impl ComputerReach for Unavailable {
    fn call(&self, _: AgentCall) -> Answer {
        let message = self.0;
        Box::pin(async move { AgentReply::Error(message.to_owned()) })
    }

    fn unavailable(&self) -> Option<String> {
        Some(self.0.to_owned())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use caudra_agent::tools::native::computer::wire::{
        AgentCall, AgentReply, AgentRequest, PROTOCOL_VERSION,
    };
    use caudra_agent::tools::native::computer::{Answer, ComputerReach};
    use caudra_storage::StateDir;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;

    use super::{
        INVALID_NODE, NOT_SERVING, OWN_MACHINE_ONLY, OverSocket, SELF_NODE, UNREACHABLE,
        computer_reach, keep, named_node, own_machine, record_path,
    };

    const NOT_A_RECORD: &str = "not a record";
    const KEPT_REASON: &str = "kept";
    const NODE: &str = "4b1d-9c2e";

    /// A reach that answers every call with why it cannot.
    struct Refusing;

    impl ComputerReach for Refusing {
        fn call(&self, _: AgentCall) -> Answer {
            Box::pin(async { AgentReply::Error(KEPT_REASON.to_owned()) })
        }

        fn unavailable(&self) -> Option<String> {
            Some(KEPT_REASON.to_owned())
        }
    }

    fn state_dir() -> (TempDir, StateDir) {
        let dir = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(dir.path().to_owned());
        (dir, state_dir)
    }

    fn listing(node: Option<&str>) -> AgentCall {
        AgentCall {
            version: PROTOCOL_VERSION,
            session: None,
            user: false,
            computer: None,
            boot: None,
            review: None,
            control: None,
            lease: None,
            node: node.map(str::to_owned),
            apps: None,
            request: AgentRequest::List,
        }
    }

    fn listed(reach: &dyn ComputerReach) -> AgentReply {
        future::block_on(reach.call(listing(None)))
    }

    /// A session without a server reaches no computers and is told why, and a node's sessions
    /// reach what the node kept only until it stops.
    #[test_case(false, NOT_SERVING ; "without_a_server")]
    #[test_case(true, KEPT_REASON ; "on_a_node")]
    fn a_session_reaches_what_its_process_kept_until_it_stops(on_node: bool, expected: &str) {
        let (_dir, state_dir) = state_dir();
        let stop = CancellationToken::new();
        if on_node {
            keep(Arc::new(Refusing), stop.clone());
        }

        let reach = computer_reach(state_dir.clone());
        stop.cancel();
        let after = computer_reach(state_dir);

        assert_eq!(reach.unavailable().as_deref(), Some(expected));
        assert_eq!(listed(&*reach), AgentReply::Error(expected.to_owned()));
        assert_eq!(after.unavailable().as_deref(), Some(NOT_SERVING));
    }

    #[test]
    fn whether_a_server_runs_is_read_off_the_asking_thread() {
        let (_dir, state_dir) = state_dir();
        let reach = Arc::new(OverSocket::new(state_dir.clone()));
        let record = record_path(&state_dir);
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        fs::write(&record, NOT_A_RECORD).unwrap();

        let before_a_call = reach.unavailable();
        listed(&*reach);
        let after_a_call = reach.unavailable().unwrap();

        assert_eq!(before_a_call.as_deref(), Some(NOT_SERVING));
        assert!(after_a_call.starts_with(UNREACHABLE), "{after_a_call}");
    }

    #[test_case(None, Ok(None) ; "no_machine")]
    #[test_case(Some(SELF_NODE), Ok(None) ; "this_machine")]
    #[test_case(Some(NODE), Ok(Some(NODE)) ; "a_linked_machine")]
    #[test_case(Some(""), Err(INVALID_NODE) ; "empty")]
    #[test_case(Some("../self"), Err(INVALID_NODE) ; "a_path")]
    #[test_case(Some("a?b"), Err(INVALID_NODE) ; "a_query")]
    fn a_call_names_a_linked_machine_by_its_id_alone(
        node: Option<&str>,
        expected: Result<Option<&str>, &str>,
    ) {
        let call = listing(node);

        assert_eq!(
            named_node(&call),
            expected.map_err(|refusal| AgentReply::Error(refusal.to_owned()))
        );
    }

    #[test_case(None, true ; "this_machine")]
    #[test_case(Some(NODE), false ; "a_linked_machine")]
    fn a_nodes_sessions_reach_only_its_own_computers(node: Option<&str>, reached: bool) {
        let refusal = own_machine(&listing(node)).err();

        assert_eq!(
            refusal,
            (!reached).then(|| AgentReply::Error(OWN_MACHINE_ONLY.to_owned()))
        );
    }
}
