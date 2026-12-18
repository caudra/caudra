//! The claim the one `caudra node` of a state directory holds on it, apart
//! from the claim of `caudra serve`, so both run on one state directory. On
//! Unix the node also answers agent browser calls, restart and stop
//! requests, and the links of the TUIs of its state on a socket of its own,
//! which the record it publishes names to this user's other Caudra
//! processes.

use std::mem;
use std::time::{Duration, Instant};

use caudra_storage::{NodeLock, StateDir, node_lock_held, node_lock_pid, try_node_lock};

use crate::instance::poll;
use crate::{NodeError, ServeError};
#[cfg(unix)]
pub use local::{NODE_RECORD_FILE, NodeRecord, read_node_record, restart_node};

/// Stops the `caudra node` of `state_dir`, if one runs, and waits up to
/// `budget` for it to let go of the state directory.
pub fn stop_node(state_dir: &StateDir, budget: Duration) -> Result<(), NodeError> {
    let deadline = Instant::now() + budget;
    #[cfg(unix)]
    if let Some(running) = read_node_record(state_dir)? {
        local::ask_to_stop(&running, budget)?;
    }
    let stopped = poll(deadline, |_| {
        Ok((!node_lock_held(state_dir).map_err(ServeError::from)?).then_some(()))
    })?;
    stopped.ok_or_else(|| NodeError::StillRunning {
        pid: node_lock_pid(state_dir),
        budget,
    })
}

/// This process's claim to be the `caudra node` of its state directory,
/// held until drop.
#[derive(Debug)]
pub struct NodeClaim {
    _lock: NodeLock,
    #[cfg(unix)]
    pub(crate) local: local::Local,
}

impl NodeClaim {
    /// Claims `state_dir` for this process, or names the node that holds it.
    pub fn take(state_dir: &StateDir) -> Result<Self, NodeError> {
        let Some(lock) = try_node_lock(state_dir).map_err(ServeError::from)? else {
            return Err(NodeError::NodeRunning(node_lock_pid(state_dir)));
        };
        Ok(Self {
            _lock: lock,
            #[cfg(unix)]
            local: local::Local::claimed(state_dir)?,
        })
    }

    /// Withdraws the record and the socket, and keeps the lock for as long
    /// as the process lives, for a stop that left sessions running: no node
    /// may start beside them.
    pub(crate) fn hold_until_exit(self) {
        #[cfg(unix)]
        self.local.withdraw();
        mem::forget(self);
    }
}

#[cfg(unix)]
mod local {
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use axum::Router;
    use axum::extract::{Request, State};
    use axum::middleware::{self, Next};
    use axum::response::Response;
    use caudra_storage::{StateDir, atomic_write_permissions};
    use serde::{Deserialize, Serialize};
    use tokio::runtime::Handle;
    use tokio_util::sync::CancellationToken;

    use crate::auth::{Auth, Secret, unauthorized};
    use crate::browser;
    use crate::client::{Client, Endpoint};
    #[cfg(target_os = "linux")]
    use crate::computers;
    use crate::instance::{
        PrivateSocket, RECORD_MODE, REQUEST_TIMEOUT, SOCKET_FILE, ensure_state_dir_private, poll,
        read_private_record, remove_if_present, remove_own_record,
    };
    use crate::link::{NodeControls, TuiLinks};
    use crate::node::{NodeState, SELF_PREFIX};
    use crate::{NodeError, ServeError, VERSION, control_pool};

    pub const NODE_RECORD_FILE: &str = "node.json";
    /// Holds the node's socket, apart from the server's.
    const NODE_SOCKET_DIRECTORY: &str = "node";

    /// Where the `caudra node` of a state directory listens, for this
    /// user's other Caudra processes. Holding the node lock decides which
    /// process is the node.
    #[derive(Clone, Debug, Serialize, Deserialize)]
    pub struct NodeRecord {
        pub pid: u32,
        pub version: String,
        pub(crate) socket: PathBuf,
        pub(crate) secret: Secret,
    }

    impl Endpoint for NodeRecord {
        fn pid(&self) -> u32 {
            self.pid
        }

        fn secret(&self) -> &Secret {
            &self.secret
        }

        fn socket(&self) -> &Path {
            &self.socket
        }
    }

    /// The record and the socket of a node that holds its claim. The drop
    /// withdraws the record while it still names this process, and the
    /// socket.
    #[derive(Debug)]
    pub(crate) struct Local {
        record_path: PathBuf,
        socket_directory: PathBuf,
        bound: Option<PrivateSocket>,
    }

    impl Local {
        /// A record left while nobody held the lock is from a node that
        /// died, so it goes before a client can read it. Nothing in the
        /// state directory is touched until it is known that no other user
        /// may write there.
        pub(super) fn claimed(state_dir: &StateDir) -> Result<Self, ServeError> {
            ensure_state_dir_private(state_dir.persistent_path())?;
            let local = Self {
                record_path: node_record_path(state_dir),
                socket_directory: state_dir.persistent_path().join(NODE_SOCKET_DIRECTORY),
                bound: None,
            };
            remove_if_present(&local.record_path)?;
            Ok(local)
        }

        /// Binds the node's socket as [`PrivateSocket::bind`] does. Nothing
        /// names it until [`Self::serve`].
        pub(crate) fn listen(&mut self) -> Result<UnixListener, ServeError> {
            let (socket, listener) = PrivateSocket::bind(&self.socket_directory)?;
            self.bound = Some(socket);
            Ok(listener)
        }

        /// Answers agent browser calls with the browsers of `state`, restart
        /// and stop requests with `controls`, and the links of TUIs with
        /// `tui_links`, on `listener` from [`Self::listen`], on `runtime`
        /// until `stop`, then publishes the record that names the socket and
        /// the node's secret.
        pub(crate) fn serve(
            &self,
            listener: UnixListener,
            state: Arc<NodeState>,
            tui_links: Arc<TuiLinks>,
            controls: NodeControls,
            runtime: &Handle,
            stop: CancellationToken,
        ) -> Result<(), ServeError> {
            let record = NodeRecord {
                pid: process::id(),
                version: VERSION.to_owned(),
                socket: self.socket_directory.join(SOCKET_FILE),
                secret: state.auth.secret().clone(),
            };
            let router = command_line_router(state, controls).merge(tui_links.routes());
            let mut pool = {
                let _context = runtime.enter();
                control_pool(listener)?
            };
            runtime.spawn(async move {
                pool.serve(&router, &stop).await;
                pool.drain().await;
            });
            let json = serde_json::to_vec(&record).map_err(|source| ServeError::Record {
                path: self.record_path.clone(),
                source,
            })?;
            atomic_write_permissions(&self.record_path, &json, RECORD_MODE)?;
            Ok(())
        }

        pub(super) fn withdraw(&self) {
            if let Err(error) = remove_own_record::<NodeRecord>(&self.record_path) {
                tracing::warn!(path = %self.record_path.display(), %error, "node record left in place");
            }
            if let Some(socket) = &self.bound {
                socket.remove();
            }
        }
    }

    impl Drop for Local {
        fn drop(&mut self) {
            self.withdraw();
        }
    }

    fn node_record_path(state_dir: &StateDir) -> PathBuf {
        state_dir.persistent_path().join(NODE_RECORD_FILE)
    }

    /// The record the `caudra node` of `state_dir` published, if one did.
    pub fn read_node_record(state_dir: &StateDir) -> Result<Option<NodeRecord>, ServeError> {
        read_private_record(&node_record_path(state_dir))
    }

    /// Asks the node `running` names to stop, unless it is gone already.
    pub(super) fn ask_to_stop(running: &NodeRecord, budget: Duration) -> Result<(), ServeError> {
        match Client::new()?.shutdown(running, REQUEST_TIMEOUT.min(budget)) {
            Ok(()) | Err(ServeError::Unreachable { .. }) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Asks the `caudra node` of `state_dir` to restart in place, and waits
    /// up to `budget` for the restarted one, which publishes a fresh secret.
    /// `None` when no node answers.
    pub fn restart_node(
        state_dir: &StateDir,
        budget: Duration,
    ) -> Result<Option<NodeRecord>, NodeError> {
        let deadline = Instant::now() + budget;
        let Some(running) = read_node_record(state_dir)? else {
            return Ok(None);
        };
        match Client::new()?.restart(&running, false, REQUEST_TIMEOUT.min(budget)) {
            Ok(()) => {}
            Err(ServeError::Unreachable { .. }) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
        let restarted = poll(deadline, |_| {
            Ok(read_node_record(state_dir)?.filter(|record| !record.secret.is(&running.secret)))
        })?;
        restarted.map(Some).ok_or(NodeError::NotBack {
            pid: running.pid,
            budget,
        })
    }

    /// The agent browser and computer routes under [`SELF_PREFIX`], where
    /// `caudra serve` answers them too, and the restart and stop requests
    /// of `controls`, for a caller with the node's secret.
    fn command_line_router(state: Arc<NodeState>, controls: NodeControls) -> Router {
        let auth = Arc::clone(&state.auth);
        let routes = browser::command_line_routes();
        #[cfg(target_os = "linux")]
        let routes = routes.merge(computers::command_line_routes().route_layer(
            middleware::from_fn_with_state(Arc::clone(&state), computers::unless_served_elsewhere),
        ));
        Router::new()
            .nest(SELF_PREFIX, routes)
            .with_state(state)
            .merge(controls.routes())
            .route_layer(middleware::from_fn_with_state(auth, secret_only))
    }

    async fn secret_only(State(auth): State<Arc<Auth>>, request: Request, next: Next) -> Response {
        if auth.holds_secret(request.headers()) {
            return next.run(request).await;
        }
        unauthorized()
    }
}
