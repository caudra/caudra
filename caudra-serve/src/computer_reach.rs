//! How a session reaches the computers of `caudra serve`: in process when this server hosts it,
//! and over the socket of the server its state directory's record names when a terminal does.
//! Sessions a `caudra node` hosts for a hub reach none, nor do sessions off Linux.

#[cfg(target_os = "linux")]
use std::sync::Weak;
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(target_os = "linux")]
use std::thread;

#[cfg(target_os = "linux")]
use caudra_agent::tools::native::computer::wire::AGENT_PATH;
use caudra_agent::tools::native::computer::wire::{AgentCall, AgentReply};
use caudra_agent::tools::native::computer::{self, Answer, ComputerReach};
use caudra_storage::StateDir;
#[cfg(target_os = "linux")]
use tokio::runtime::Handle;
#[cfg(target_os = "linux")]
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
#[cfg(target_os = "linux")]
use tokio_util::task::AbortOnDropHandle;

#[cfg(target_os = "linux")]
use crate::client::Client;
#[cfg(target_os = "linux")]
use crate::computers::{CALL_TIMEOUT, reply};
#[cfg(target_os = "linux")]
use crate::instance::{ServeRecord, read_record, record_path};
#[cfg(target_os = "linux")]
use crate::node::NodeState;

#[cfg(target_os = "linux")]
const STOPPING: &str = "the server is stopping";
#[cfg(target_os = "linux")]
const NOT_SERVING: &str = "computer is unavailable: no `caudra serve` is running for this state directory. Start it with `caudra serve`, which runs the computers.";
#[cfg(target_os = "linux")]
const UNREACHABLE: &str = "could not reach `caudra serve`";
#[cfg(target_os = "linux")]
const CALL_LOST: &str = "the computer call ended without an answer";
const ON_NODE: &str = "computer is unavailable in sessions `caudra node` runs for a hub; use it from a session on the machine that runs `caudra serve`";
#[cfg(not(target_os = "linux"))]
const NOT_LINUX: &str = "computer is unavailable: computers run only on Linux";

/// The reach a `caudra node` installed, and what stops that node.
static KEPT: Mutex<Option<(CancellationToken, Arc<dyn ComputerReach>)>> = Mutex::new(None);

/// The sessions this server hosts reach its computers in process, on the server's runtime.
#[cfg(target_os = "linux")]
struct InProcess {
    node: Weak<NodeState>,
    runtime: Handle,
}

#[cfg(target_os = "linux")]
impl ComputerReach for InProcess {
    /// The answer to `call`, which stops reading a command's output when the caller drops it.
    fn call(&self, call: AgentCall) -> Answer {
        let node = self.node.upgrade();
        let answering = AbortOnDropHandle::new(self.runtime.spawn(async move {
            match node {
                Some(node) => reply(&node, call).await,
                None => AgentReply::Error(STOPPING.to_owned()),
            }
        }));
        Box::pin(async move {
            answering
                .await
                .unwrap_or_else(|_| AgentReply::Error(STOPPING.to_owned()))
        })
    }

    fn unavailable(&self) -> Option<String> {
        match self.node.strong_count() {
            0 => Some(STOPPING.to_owned()),
            _ => None,
        }
    }
}

/// A terminal's sessions reach the computers of the `caudra serve` of `state_dir`.
#[cfg(target_os = "linux")]
struct OverSocket {
    state_dir: StateDir,
}

#[cfg(target_os = "linux")]
impl ComputerReach for OverSocket {
    /// The answer to `call`, whose request the thread making it drops once the caller dropped
    /// the answer.
    fn call(&self, call: AgentCall) -> Answer {
        let state_dir = self.state_dir.clone();
        let (mut answered, answer) = oneshot::channel();
        thread::spawn(move || {
            let reply = served(&state_dir).and_then(|record| {
                Client::new()
                    .and_then(|client| {
                        client.agent_call(
                            &record,
                            AGENT_PATH,
                            &call,
                            CALL_TIMEOUT,
                            answered.closed(),
                        )
                    })
                    .map_err(|error| format!("{UNREACHABLE}: {error}"))
            });
            let _ = answered.send(reply.unwrap_or_else(AgentReply::Error));
        });
        Box::pin(async move {
            answer
                .await
                .unwrap_or_else(|_| AgentReply::Error(CALL_LOST.to_owned()))
        })
    }

    fn unavailable(&self) -> Option<String> {
        served(&self.state_dir).err()
    }
}

#[cfg(target_os = "linux")]
fn served(state_dir: &StateDir) -> Result<ServeRecord, String> {
    match read_record(&record_path(state_dir)) {
        Ok(Some(record)) => Ok(record),
        Ok(None) => Err(NOT_SERVING.to_owned()),
        Err(error) => Err(format!("{UNREACHABLE}: {error}")),
    }
}

/// Answers every call with why none can succeed.
struct Unavailable(&'static str);

impl ComputerReach for Unavailable {
    fn call(&self, _: AgentCall) -> Answer {
        let message = self.0;
        Box::pin(async move { AgentReply::Error(message.to_owned()) })
    }

    fn unavailable(&self) -> Option<String> {
        Some(self.0.to_owned())
    }
}

/// Makes this server's computers the ones the sessions this process hosts reach.
#[cfg(target_os = "linux")]
pub(crate) fn serve_sessions(node: &Arc<NodeState>, runtime: Handle) {
    computer::install(Arc::new(InProcess {
        node: Arc::downgrade(node),
        runtime,
    }));
}

/// Leaves the sessions a `caudra node` hosts without computers until `stop`, through a settings
/// reload too.
pub(crate) fn serve_no_sessions(stop: CancellationToken) {
    let reach: Arc<dyn ComputerReach> = Arc::new(Unavailable(ON_NODE));
    *KEPT.lock().unwrap_or_else(PoisonError::into_inner) = Some((stop, Arc::clone(&reach)));
    computer::install(reach);
}

/// How this process's sessions reach computers: not at all while the `caudra node` it runs
/// lives, else over the socket of the `caudra serve` of `state_dir`.
pub fn computer_reach(state_dir: StateDir) -> Arc<dyn ComputerReach> {
    let kept = KEPT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .filter(|(stop, _)| !stop.is_cancelled())
        .map(|(_, reach)| Arc::clone(reach));
    kept.unwrap_or_else(|| over_socket(state_dir))
}

#[cfg(target_os = "linux")]
fn over_socket(state_dir: StateDir) -> Arc<dyn ComputerReach> {
    Arc::new(OverSocket { state_dir })
}

#[cfg(not(target_os = "linux"))]
fn over_socket(_: StateDir) -> Arc<dyn ComputerReach> {
    Arc::new(Unavailable(NOT_LINUX))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use caudra_agent::tools::native::computer::wire::{AgentRequest, PROTOCOL_VERSION};
    use futures_lite::future;
    use tempfile::TempDir;

    use super::*;

    fn state_dir() -> (TempDir, StateDir) {
        let dir = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(dir.path().to_owned());
        (dir, state_dir)
    }

    fn listed(reach: &dyn ComputerReach) -> AgentReply {
        future::block_on(reach.call(AgentCall {
            version: PROTOCOL_VERSION,
            session: None,
            request: AgentRequest::List,
        }))
    }

    #[test]
    fn a_terminal_without_a_server_is_told_to_start_one() {
        let (_dir, state_dir) = state_dir();

        let reach = computer_reach(state_dir);

        assert_eq!(reach.unavailable().as_deref(), Some(NOT_SERVING));
        assert_eq!(listed(&*reach), AgentReply::Error(NOT_SERVING.to_owned()));
    }

    #[test]
    fn sessions_of_a_node_reach_no_computers_until_it_stops() {
        let (_dir, state_dir) = state_dir();
        let stop = CancellationToken::new();

        serve_no_sessions(stop.clone());
        let on_node = computer_reach(state_dir.clone());
        stop.cancel();
        let after = computer_reach(state_dir);

        assert_eq!(on_node.unavailable().as_deref(), Some(ON_NODE));
        assert_eq!(listed(&*on_node), AgentReply::Error(ON_NODE.to_owned()));
        assert_eq!(after.unavailable().as_deref(), Some(NOT_SERVING));
    }
}
