//! How a session reaches a browser: in process when this server hosts it, and over the socket
//! of the server its state directory's record names when a terminal does. A linked process
//! decides per call, so a server running for its state directory always runs the browser.

use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use caudra_agent::tools::native::browser::{Answer, BrowserReach};
use caudra_browser::agent::{AgentCall, AgentReply};
use caudra_browser::deck_export::EXPORT_DEADLINE;
use caudra_browser::discover::{self, Places};
use caudra_storage::StateDir;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio_util::task::AbortOnDropHandle;

use super::{Browsers, answer};
use crate::client::Client;
use crate::instance::{read_record, record_path, served_elsewhere};

/// Longer than the longest call: a `wait_for` of a minute on a page still loading, or a drawing
/// export, whose deadline counts starting the browser.
pub(super) const AGENT_CALL_TIMEOUT: Duration = Duration::from_secs(120);
const _: () = assert!(AGENT_CALL_TIMEOUT.as_secs() > EXPORT_DEADLINE.as_secs());
const STOPPING: &str = "The server is stopping";
pub(super) const NOT_SERVING: &str = "browser is unavailable: no `caudra serve` is running for this state directory. Start it with `caudra serve`, which runs the browser.";
pub(super) const UNREACHABLE: &str = "could not reach `caudra serve`";
const CALL_LOST: &str = "the browser call ended without an answer";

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

/// A terminal's sessions reach the browsers of the server `state_dir`'s record names, while one
/// runs.
pub(super) struct OverSocket {
    pub state_dir: StateDir,
    pub places: Places,
}

impl BrowserReach for OverSocket {
    /// The answer to `call`, whose request the thread making it drops once the caller dropped
    /// the answer, which ends the server's work on it.
    fn call(&self, call: AgentCall) -> Answer {
        let state_dir = self.state_dir.clone();
        let (mut answered, answer) = oneshot::channel();
        thread::spawn(move || {
            let reply = over_socket(&state_dir, &call, answered.closed());
            let _ = answered.send(reply);
        });
        Box::pin(async move {
            answer
                .await
                .unwrap_or_else(|_| AgentReply::Error(CALL_LOST.to_owned()))
        })
    }

    fn unavailable(&self) -> Option<String> {
        match read_record(&record_path(&self.state_dir)) {
            Ok(Some(_)) => discover::discover(&self.places)
                .err()
                .map(|missing| missing.to_string()),
            Ok(None) => Some(NOT_SERVING.to_owned()),
            Err(error) => Some(format!("{UNREACHABLE}: {error}")),
        }
    }
}

/// A linked process's sessions reach the browsers of the `caudra serve` of its state directory
/// while another process serves it, and this process's own otherwise. Each call decides anew,
/// and stops this process's browsers once another process serves, so that server can take their
/// profiles.
pub(super) struct Linked {
    pub here: InProcess,
    pub served: OverSocket,
}

impl Linked {
    /// Whether another process serves `state_dir`, stopping this process's browsers when one does.
    fn yields(here: &InProcess, state_dir: &StateDir) -> bool {
        let elsewhere = served_elsewhere(state_dir);
        if elsewhere {
            here.browsers.yield_to_server(&here.runtime);
        }
        elsewhere
    }
}

enum Routed {
    Answered(AgentReply),
    Here(AgentCall),
}

impl BrowserReach for Linked {
    fn call(&self, call: AgentCall) -> Answer {
        let state_dir = self.served.state_dir.clone();
        let here = self.here.clone();
        let deciding = self.here.clone();
        let (mut routed, route) = oneshot::channel();
        thread::spawn(move || {
            let decided = if Self::yields(&deciding, &state_dir) {
                Routed::Answered(over_socket(&state_dir, &call, routed.closed()))
            } else {
                Routed::Here(call)
            };
            let _ = routed.send(decided);
        });
        Box::pin(async move {
            match route.await {
                Ok(Routed::Answered(reply)) => reply,
                Ok(Routed::Here(call)) => here.call(call).await,
                Err(_) => AgentReply::Error(CALL_LOST.to_owned()),
            }
        })
    }

    fn unavailable(&self) -> Option<String> {
        if Self::yields(&self.here, &self.served.state_dir) {
            self.served.unavailable()
        } else {
            self.here.unavailable()
        }
    }
}

/// The server's answer to `call`, unless `cancelled` resolves first.
fn over_socket(
    state_dir: &StateDir,
    call: &AgentCall,
    cancelled: impl Future<Output = ()>,
) -> AgentReply {
    let record = match read_record(&record_path(state_dir)) {
        Ok(Some(record)) => record,
        Ok(None) => return AgentReply::Error(NOT_SERVING.to_owned()),
        Err(error) => return AgentReply::Error(format!("{UNREACHABLE}: {error}")),
    };
    Client::new()
        .and_then(|client| client.browser(&record, call, AGENT_CALL_TIMEOUT, cancelled))
        .unwrap_or_else(|error| AgentReply::Error(format!("{UNREACHABLE}: {error}")))
}

/// How this process's sessions reach a browser while the server of `state_dir` runs: the
/// executable `[browser] executable` names, else the one discovery finds, with downloads under
/// `cache`.
pub fn over_socket_reach(
    state_dir: StateDir,
    executable: Option<PathBuf>,
    cache: PathBuf,
) -> Arc<dyn BrowserReach> {
    Arc::new(OverSocket {
        state_dir,
        places: Browsers::places(executable, &cache),
    })
}
