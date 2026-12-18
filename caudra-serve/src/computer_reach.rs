//! How a session reaches the computers of `caudra serve`: in process when this server hosts it,
//! and over the socket of the server its state directory's record names when a terminal does.
//! Sessions a `caudra node` hosts for a hub reach none, nor do sessions off Linux.

#[cfg(target_os = "linux")]
use std::sync::Weak;
use std::sync::{Arc, Mutex, PoisonError};
#[cfg(target_os = "linux")]
use std::thread;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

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
/// How long what the server's record said answers [`ComputerReach::unavailable`] before a
/// thread reads it again.
#[cfg(target_os = "linux")]
const RECORD_FRESH: Duration = Duration::from_secs(2);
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

/// A terminal's sessions reach the computers of the `caudra serve` of `state_dir`. The server's
/// record is read on threads of its own, never on the async worker that asks whether computers
/// are reachable.
#[cfg(target_os = "linux")]
struct OverSocket {
    state_dir: StateDir,
    known: Arc<Mutex<Known>>,
}

/// What the server's record last said.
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
            unavailable: served(&state_dir).err(),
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
            let record = served(&state_dir);
            note(&known, record.as_ref().err().cloned());
            let reply = record.and_then(|record| {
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

    /// What the record said when last read, which a thread reads again once that is stale.
    fn unavailable(&self) -> Option<String> {
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.read_at.elapsed() >= RECORD_FRESH && !known.reading {
            known.reading = true;
            let state_dir = self.state_dir.clone();
            let rereading = Arc::clone(&self.known);
            thread::spawn(move || note(&rereading, served(&state_dir).err()));
        }
        known.unavailable.clone()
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
    Arc::new(OverSocket::new(state_dir))
}

#[cfg(not(target_os = "linux"))]
fn over_socket(_: StateDir) -> Arc<dyn ComputerReach> {
    Arc::new(Unavailable(NOT_LINUX))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use caudra_agent::tools::native::computer::ComputerReach;
    use caudra_agent::tools::native::computer::wire::{
        AgentCall, AgentReply, AgentRequest, PROTOCOL_VERSION,
    };
    use caudra_storage::StateDir;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;
    use tokio_util::sync::CancellationToken;

    use super::{
        NOT_SERVING, ON_NODE, OverSocket, UNREACHABLE, computer_reach, record_path,
        serve_no_sessions,
    };

    const NOT_A_RECORD: &str = "not a record";

    fn state_dir() -> (TempDir, StateDir) {
        let dir = TempDir::new().unwrap();
        let state_dir = StateDir::from_path(dir.path().to_owned());
        (dir, state_dir)
    }

    fn listed(reach: &dyn ComputerReach) -> AgentReply {
        future::block_on(reach.call(AgentCall {
            version: PROTOCOL_VERSION,
            session: None,
            computer: None,
            control: None,
            lease: None,
            request: AgentRequest::List,
        }))
    }

    /// A session reaches no computers without a server, nor on a node until it stops, and is
    /// told why.
    #[test_case(false, NOT_SERVING ; "without_a_server")]
    #[test_case(true, ON_NODE ; "on_a_node")]
    fn a_session_that_reaches_no_computers_is_told_why(on_node: bool, expected: &str) {
        let (_dir, state_dir) = state_dir();
        let stop = CancellationToken::new();
        if on_node {
            serve_no_sessions(stop.clone());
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
}
