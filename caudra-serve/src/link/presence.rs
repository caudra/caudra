//! A TUI beside the `caudra node` of its state directory holds a connection
//! to the node's socket while both run. Meanwhile the node reaches the
//! TUI's folders as well as its own, and serves the machine's terminals,
//! browsers and management in the TUI's place. Each side learns that the
//! other went when the connection closes, which the kernel does for a
//! process that died too.

use std::io;
use std::path::PathBuf;
use std::process;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use caudra_storage::StateDir;
use http::StatusCode;
use http::header::{CONNECTION, UPGRADE};
use hyper_util::rt::TokioIo;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader,
};
use tokio::time;
use tokio_util::sync::CancellationToken;

use super::dial::Backoff;
use super::policy::{LiveNodePolicy, PolicySnapshot};
use crate::acp_socket::single;
use crate::client;
use crate::node::{NodeState, SELF_PREFIX};
use crate::node_instance::read_node_record;
use crate::websocket::{CONNECTION_UPGRADE, switching};

/// Where the node takes the connections of TUIs, under [`SELF_PREFIX`].
const PRESENCE_PATH: &str = "/node/tuis";
const PRESENCE_PROTOCOL: &str = "caudra-tui-presence";
const NOT_AN_UPGRADE: &str = "This route takes only an upgrade to caudra-tui-presence\n";
/// Far above any list of folders.
const MAX_LINE_BYTES: u64 = 1024 * 1024;
const UNENDED_LINE: &str = "a presence message ended without a newline within its limit";
/// The longest a TUI waits before it looks for a node again, so it finds
/// one that starts later within this. Each look reads one small record.
const NODE_LOOK_EVERY: Duration = Duration::from_secs(2);

static LENDERS: AtomicU64 = AtomicU64::new(0);

/// What a TUI tells the node when it connects, and again each time its
/// folders change.
#[derive(Serialize, Deserialize)]
struct Presence {
    pid: u32,
    roots: Vec<PathBuf>,
}

/// The node's answer to each [`Presence`]: it reaches those folders and
/// serves the machine in the TUI's place.
#[derive(Serialize, Deserialize)]
struct Serving {
    pid: u32,
}

/// What the node lent hubs of one TUI's folders, taken back on drop.
struct Lent {
    policy: LiveNodePolicy,
    lender: u64,
}

impl Drop for Lent {
    fn drop(&mut self) {
        if let Err(error) = self.policy.withdraw_roots(self.lender) {
            tracing::warn!(%error, "could not take back the folders of a TUI that went");
        }
    }
}

/// The node's route for TUI connections.
pub(crate) fn tui_routes() -> Router<Arc<NodeState>> {
    Router::new().route(PRESENCE_PATH, get(connected))
}

async fn connected(State(state): State<Arc<NodeState>>, mut request: Request) -> Response {
    let upgrades = single(request.headers(), UPGRADE) == Some(PRESENCE_PROTOCOL)
        && single(request.headers(), CONNECTION)
            .is_some_and(|value| value.eq_ignore_ascii_case(CONNECTION_UPGRADE));
    let Some(policy) = state.policy.clone().filter(|_| upgrades) else {
        return (StatusCode::BAD_REQUEST, NOT_AN_UPGRADE).into_response();
    };
    let upgrading = hyper::upgrade::on(&mut request);
    tokio::spawn(state.stop.clone().run_until_cancelled_owned(async move {
        match upgrading.await {
            Ok(upgraded) => lend(policy, TokioIo::new(upgraded)).await,
            Err(error) => tracing::debug!(%error, "a TUI's connection did not finish upgrading"),
        }
    }));
    switching(PRESENCE_PROTOCOL)
}

/// Lets hubs reach the folders each [`Presence`] on `connection` names,
/// answering each, until the connection closes.
async fn lend(policy: LiveNodePolicy, connection: impl AsyncRead + AsyncWrite + Unpin) {
    let lent = Lent {
        policy,
        lender: LENDERS.fetch_add(1, Ordering::Relaxed),
    };
    let (read, mut write) = tokio::io::split(connection);
    let mut read = BufReader::new(read);
    let ended: io::Result<()> = async {
        while let Some(presence) = receive::<Presence>(&mut read).await? {
            let roots: Vec<PathBuf> = presence
                .roots
                .iter()
                .filter_map(|root| root.canonicalize().ok())
                .collect();
            tracing::info!(
                tui = presence.pid,
                ?roots,
                "a TUI beside this node lent its folders"
            );
            lent.policy.lend_roots(lent.lender, roots)?;
            send(&mut write, &Serving { pid: process::id() }).await?;
        }
        Ok(())
    }
    .await;
    if let Err(error) = ended {
        tracing::debug!(%error, "a TUI's connection ended with an error");
    }
}

/// Holds a connection to the `caudra node` of `state_dir` while one runs
/// and linking is on, so the node reaches this TUI's folders and `policy`
/// yields the machine's terminals and browsers to it. Looks for a node
/// again with backoff, at most [`NODE_LOOK_EVERY`] apart, until `stop`.
pub(super) async fn follow_node(
    state_dir: StateDir,
    policy: LiveNodePolicy,
    stop: CancellationToken,
) {
    let mut backoff = Backoff::default();
    loop {
        tokio::select! {
            () = policy.enabled() => {}
            () = stop.cancelled() => return,
        }
        let served = tokio::select! {
            served = lend_to_node(&state_dir, &policy) => served,
            () = policy.disabled() => false,
            () = stop.cancelled() => return,
        };
        if let Err(error) = policy.set_node_serves(None) {
            tracing::warn!(%error, "could not take back the services a node served");
        }
        if served {
            backoff = Backoff::default();
        }
        tokio::select! {
            () = time::sleep(backoff.next_wait().min(NODE_LOOK_EVERY)) => {}
            () = stop.cancelled() => return,
        }
    }
}

/// Lends this TUI's folders to the node of `state_dir`, if one runs, and
/// lets it serve the machine until the connection closes. Whether the node
/// took them.
async fn lend_to_node(state_dir: &StateDir, policy: &LiveNodePolicy) -> bool {
    let record = match read_node_record(state_dir) {
        Ok(Some(record)) => record,
        Ok(None) => return false,
        Err(error) => {
            tracing::debug!(%error, "could not read the node's record");
            return false;
        }
    };
    let path = format!("{SELF_PREFIX}{PRESENCE_PATH}");
    let upgraded = match client::upgrade(&record, &path, PRESENCE_PROTOCOL).await {
        Ok(upgraded) => upgraded,
        Err(error) => {
            tracing::debug!(%error, "the node of this state took no connection");
            return false;
        }
    };
    let (read, mut write) = tokio::io::split(TokioIo::new(upgraded));
    let mut read = BufReader::new(read);
    let mut changes = policy.subscribe();
    let mut roots = own_roots(&changes.borrow_and_update());
    let served = async {
        send(&mut write, &presence(roots.clone())).await?;
        receive::<Serving>(&mut read).await
    };
    let node = match served.await {
        Ok(Some(serving)) => serving.pid,
        Ok(None) => return false,
        Err(error) => {
            tracing::debug!(%error, "the node of this state did not take this TUI's folders");
            return false;
        }
    };
    if let Err(error) = policy.set_node_serves(Some(node)) {
        tracing::warn!(%error, "could not yield the machine's services to the node");
        return false;
    }
    tracing::info!(
        node,
        "caudra node serves this machine's terminals and browsers"
    );
    let answers = async { while let Ok(Some(_)) = receive::<Serving>(&mut read).await {} };
    let relend = async {
        while changes.changed().await.is_ok() {
            let current = own_roots(&changes.borrow_and_update());
            if current != roots {
                roots = current;
                if send(&mut write, &presence(roots.clone())).await.is_err() {
                    return;
                }
            }
        }
    };
    tokio::select! {
        () = answers => {}
        () = relend => {}
    }
    true
}

fn own_roots(snapshot: &PolicySnapshot) -> Vec<PathBuf> {
    snapshot.policy.roots.paths().into_owned()
}

fn presence(roots: Vec<PathBuf>) -> Presence {
    Presence {
        pid: process::id(),
        roots,
    }
}

/// The next message on `reader`, `None` once it closed.
async fn receive<T: DeserializeOwned>(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<Option<T>> {
    let mut line = Vec::new();
    if (&mut *reader)
        .take(MAX_LINE_BYTES)
        .read_until(b'\n', &mut line)
        .await?
        == 0
    {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, UNENDED_LINE));
    }
    serde_json::from_slice(&line)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

async fn send(writer: &mut (impl AsyncWrite + Unpin), message: &impl Serialize) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}
