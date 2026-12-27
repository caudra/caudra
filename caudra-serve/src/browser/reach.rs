//! How a session reaches a browser: in process when this server hosts it, and over the socket
//! of the server or the node its state directory's record names when a terminal does. A linked
//! process decides per call, so a server running for its state directory always runs the
//! browser, and a node does while no server runs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use caudra_agent::tools::native::browser::{Answer, BrowserReach};
use caudra_browser::agent::{AGENT_PATH, AgentCall, AgentReply};
use caudra_browser::deck_export::EXPORT_DEADLINE;
use caudra_browser::discover::{self, Places};
use caudra_storage::StateDir;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;

use super::{Browsers, answer};
use crate::ServeError;
use crate::client::{Client, Endpoint};
use crate::instance::{ServiceHost, read_record, record_path, service_host};
use crate::node::SELF_NODE;
#[cfg(unix)]
use crate::node_instance::read_node_record;

/// Longer than the longest call: a `wait_for` of a minute on a page still loading, or a drawing
/// export, whose deadline counts starting the browser.
pub(super) const AGENT_CALL_TIMEOUT: Duration = Duration::from_secs(120);
const _: () = assert!(AGENT_CALL_TIMEOUT.as_secs() > EXPORT_DEADLINE.as_secs());
const STOPPING: &str = "The server is stopping";
pub(crate) const NOT_SERVING: &str = "browser is unavailable: no `caudra serve` is running for this state directory. Start it with `caudra serve`, which runs the browser.";
pub(super) const UNREACHABLE: &str = "could not reach `caudra serve`";
#[cfg(unix)]
pub(crate) const NODE_UNREACHABLE: &str = "could not reach `caudra node`";
const CALL_LOST: &str = "the browser call ended without an answer";
const SERVE_UNREACHED: Unreached = Unreached {
    absent: NOT_SERVING,
    unreachable: UNREACHABLE,
};
#[cfg(unix)]
const NODE_UNREACHED: Unreached = Unreached {
    absent: NODE_UNREACHABLE,
    unreachable: NODE_UNREACHABLE,
};

/// The reach the linked process this process runs installed, and what stops that process.
static LINKED: Mutex<Option<(CancellationToken, Arc<dyn BrowserReach>)>> = Mutex::new(None);

/// The sessions this server hosts reach its browsers in process, on the server's runtime.
#[derive(Clone)]
pub(super) struct InProcess {
    pub browsers: Arc<Browsers>,
    pub runtime: Handle,
}

impl BrowserReach for InProcess {
    /// The answer to `call`, whose work stops when the caller drops it, as dropping the call does
    /// over the socket: an approval it asked for is withdrawn then.
    fn call(&self, call: AgentCall) -> Answer {
        let answering =
            AbortOnDropHandle::new(self.runtime.spawn(answer(Arc::clone(&self.browsers), call)));
        Box::pin(async move {
            answering
                .await
                .unwrap_or_else(|_| AgentReply::Error(STOPPING.to_owned()))
        })
    }

    fn unavailable(&self) -> Option<String> {
        self.browsers.unavailable()
    }
}

/// A terminal can use the node while Serve is absent. A session holder cannot.
pub(super) struct OverSocket {
    pub state_dir: StateDir,
    pub places: Places,
    pub serve_only: bool,
}

impl OverSocket {
    /// The process this reach calls for `state_dir`. With neither running it reads the server's
    /// record, so it is told none runs.
    fn host(state_dir: &StateDir, serve_only: bool) -> ServiceHost {
        if serve_only {
            return ServiceHost::Serve;
        }
        match service_host(state_dir, false) {
            ServiceHost::Here => ServiceHost::Serve,
            host => host,
        }
    }
}

impl BrowserReach for OverSocket {
    /// The answer to `call`, whose request the thread making it drops once the caller dropped
    /// the answer, which ends the server's work on it.
    fn call(&self, call: AgentCall) -> Answer {
        let state_dir = self.state_dir.clone();
        let serve_only = self.serve_only;
        let (mut answered, answer) = oneshot::channel();
        thread::spawn(move || {
            let host = Self::host(&state_dir, serve_only);
            let reply = over_socket(&state_dir, host, &call, answered.closed());
            let _ = answered.send(reply);
        });
        Box::pin(async move {
            answer
                .await
                .unwrap_or_else(|_| AgentReply::Error(CALL_LOST.to_owned()))
        })
    }

    fn unavailable(&self) -> Option<String> {
        let host = Self::host(&self.state_dir, self.serve_only);
        unavailable_over_socket(&self.state_dir, host, &self.places)
    }
}

/// A linked process's sessions reach the browsers of the `caudra serve` of its state directory
/// while another process serves it, else those of its `caudra node` unless this process is that
/// node, and this process's own otherwise. Each call decides anew, and stops this process's
/// browsers once another process runs them, so that process can take their profiles.
pub(super) struct Linked {
    pub here: InProcess,
    pub served: OverSocket,
    pub node_here: bool,
}

impl Linked {
    /// The process that runs the browsers now, stopping this process's when another does.
    fn host(here: &InProcess, state_dir: &StateDir, node_here: bool) -> ServiceHost {
        let host = service_host(state_dir, node_here);
        if host != ServiceHost::Here {
            here.browsers.yield_to_server(&here.runtime);
        }
        host
    }
}

enum Routed {
    Answered(AgentReply),
    Here(Box<AgentCall>),
}

impl BrowserReach for Linked {
    fn call(&self, call: AgentCall) -> Answer {
        let state_dir = self.served.state_dir.clone();
        let node_here = self.node_here;
        let here = self.here.clone();
        let deciding = self.here.clone();
        let (mut routed, route) = oneshot::channel();
        thread::spawn(move || {
            let decided = match Self::host(&deciding, &state_dir, node_here) {
                ServiceHost::Here => Routed::Here(Box::new(call)),
                host => Routed::Answered(over_socket(&state_dir, host, &call, routed.closed())),
            };
            let _ = routed.send(decided);
        });
        Box::pin(async move {
            match route.await {
                Ok(Routed::Answered(reply)) => reply,
                Ok(Routed::Here(call)) => here.call(*call).await,
                Err(_) => AgentReply::Error(CALL_LOST.to_owned()),
            }
        })
    }

    fn unavailable(&self) -> Option<String> {
        match Self::host(&self.here, &self.served.state_dir, self.node_here) {
            ServiceHost::Here => self.here.unavailable(),
            host => unavailable_over_socket(&self.served.state_dir, host, &self.served.places),
        }
    }
}

/// What a caller is told while the process that runs the browsers cannot be reached.
struct Unreached {
    /// While the process published no record.
    absent: &'static str,
    /// Before the error that kept the call from it.
    unreachable: &'static str,
}

/// The answer to `call` of the process `host` names, `caudra serve` for [`ServiceHost::Here`],
/// unless `cancelled` resolves first.
fn over_socket(
    state_dir: &StateDir,
    host: ServiceHost,
    call: &AgentCall,
    cancelled: impl Future<Output = ()>,
) -> AgentReply {
    let answered = match host {
        #[cfg(unix)]
        ServiceHost::Node => published(read_node_record(state_dir), &NODE_UNREACHED)
            .and_then(|record| ask(&record, call, cancelled, &NODE_UNREACHED)),
        ServiceHost::Serve | ServiceHost::Here => {
            published(read_record(&record_path(state_dir)), &SERVE_UNREACHED)
                .and_then(|record| ask(&record, call, cancelled, &SERVE_UNREACHED))
        }
    };
    answered.unwrap_or_else(AgentReply::Error)
}

/// Why sessions cannot reach the browsers of the process `host` names, as [`over_socket`] reads
/// it, `None` when they can.
fn unavailable_over_socket(
    state_dir: &StateDir,
    host: ServiceHost,
    places: &Places,
) -> Option<String> {
    let found = match host {
        #[cfg(unix)]
        ServiceHost::Node => published(read_node_record(state_dir), &NODE_UNREACHED).map(drop),
        ServiceHost::Serve | ServiceHost::Here => {
            published(read_record(&record_path(state_dir)), &SERVE_UNREACHED).map(drop)
        }
    };
    match found {
        Ok(()) => discover::discover(places)
            .err()
            .map(|missing| missing.to_string()),
        Err(unreached) => Some(unreached),
    }
}

fn published<R>(read: Result<Option<R>, ServeError>, unreached: &Unreached) -> Result<R, String> {
    match read {
        Ok(Some(record)) => Ok(record),
        Ok(None) => Err(unreached.absent.to_owned()),
        Err(error) => Err(format!("{}: {error}", unreached.unreachable)),
    }
}

fn ask(
    record: &impl Endpoint,
    call: &AgentCall,
    cancelled: impl Future<Output = ()>,
    unreached: &Unreached,
) -> Result<AgentReply, String> {
    Client::new()
        .and_then(|client| {
            client.agent_call(
                record,
                SELF_NODE,
                AGENT_PATH,
                call,
                None,
                AGENT_CALL_TIMEOUT,
                cancelled,
            )
        })
        .map_err(|error| format!("{}: {error}", unreached.unreachable))
}

/// Keeps `reach`, the one a linked process installed, as the one [`browser_reach`] answers until
/// `stop`.
pub(super) fn keep_linked(reach: Arc<dyn BrowserReach>, stop: CancellationToken) {
    *LINKED.lock().unwrap_or_else(PoisonError::into_inner) = Some((stop, reach));
}

/// How this process's sessions reach a browser: as the linked process it runs decides until that
/// process stops, else over the socket of the server or the node of `state_dir`, with the
/// executable `[browser] executable` names, else the one discovery finds, and downloads under
/// `cache`.
pub fn browser_reach(
    state_dir: StateDir,
    executable: Option<PathBuf>,
    cache: PathBuf,
) -> Arc<dyn BrowserReach> {
    let linked = LINKED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(stop, _)| !stop.is_cancelled())
        .map(|(_, reach)| Arc::clone(reach));
    linked.unwrap_or_else(|| {
        Arc::new(OverSocket {
            state_dir,
            places: Browsers::places(executable, &cache),
            serve_only: false,
        })
    })
}
