//! What the terminal a `caudra node` runs in, and on Unix this user's other
//! Caudra processes on its socket, drive it with, and the hub rows its block
//! follows.

use std::io;

#[cfg(unix)]
use axum::Router;
#[cfg(unix)]
use axum::extract::State;
#[cfg(unix)]
use axum::response::Response;
#[cfg(unix)]
use axum::routing::post;
use caudra_link::{HubPin, Management};
#[cfg(unix)]
use http::StatusCode;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::controls::{LinkPhase, LinkWatch, LinkedControl, hub_id};
use super::dial::Hub;
use super::headless::{NodeError, hub_status};
use crate::console::{self, HubRow};
#[cfg(unix)]
use crate::restart::{RESTART_PATH, accepted};
use crate::restart::{Restarts, restart_in_place};
#[cfg(unix)]
use crate::routes::SHUTDOWN_PATH;
use crate::{StopCause, StopSignal, TERMINAL_SOURCE, stop_from_terminal};

#[cfg(unix)]
const SOCKET_SOURCE: &str = "socket";
const SECURE_LINK_SCHEME: &str = "wss";
const SECURE_PAGE_SCHEME: &str = "https";
const PAGE_SCHEME: &str = "http";
/// Where the web UI shows a node, before its id.
pub(super) const NODE_PAGE_PATH: &str = "/nodes/";

/// What a running node's own terminal drives it with: a restart in place, a
/// stop, pausing its links, and what tells how they stand.
#[derive(Clone)]
pub struct NodeControls {
    control: LinkedControl,
    /// The hubs the node dials, in the order it started dialing them.
    hubs: Vec<Hub>,
    stop: CancellationToken,
    cause: StopCause,
    restarts: Option<Restarts>,
}

impl NodeControls {
    pub(super) fn new(
        control: LinkedControl,
        stop: CancellationToken,
        cause: StopCause,
        restarts: Option<Restarts>,
    ) -> Self {
        Self {
            hubs: control.hubs(),
            control,
            stop,
            cause,
            restarts,
        }
    }

    /// Checks the binary, then stops the node for a restart in place, or
    /// says why it keeps running instead. Blocks while the check runs.
    pub fn restart(&self) -> Result<(), String> {
        self.restart_for(TERMINAL_SOURCE)
    }

    fn restart_for(&self, source: &str) -> Result<(), String> {
        restart_in_place(
            self.restarts.as_ref(),
            &self.stop,
            &self.cause,
            source,
            false,
        )
    }

    /// What this user's other Caudra processes ask of the node on its
    /// socket: a restart in place, and a stop.
    #[cfg(unix)]
    pub(crate) fn routes(self) -> Router {
        Router::new()
            .route(RESTART_PATH, post(restart))
            .route(SHUTDOWN_PATH, post(shutdown))
            .with_state(self)
    }

    /// Stops the node as `signal` would.
    pub fn stop(&self, signal: StopSignal) {
        stop_from_terminal(&self.stop, &self.cause, signal);
    }

    pub fn stopping(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// Pauses every link, or resumes them once paused.
    pub fn toggle_pause(&self) -> Result<(), NodeError> {
        self.control.set_enabled(!self.control.policy().enabled)
    }

    /// How the link to each hub the node dials stands now, then what `caudra
    /// link status` prints for every paired hub, or why no hub is paired
    /// when the node dials none.
    pub fn status(&self) -> Result<String, NodeError> {
        let store = &self.control.dialer.store;
        let paired = (!store.pins()?.is_empty() || self.hubs.is_empty())
            .then(|| hub_status(store, None))
            .transpose()?;
        Ok(hub_rows(&self.control, &self.hubs)
            .iter()
            .map(HubRow::line)
            .chain(paired)
            .collect::<Vec<_>>()
            .join("\n"))
    }

    /// The address of this node's page in the web UI of a paired hub it
    /// dials: the one that manages it, else the first linked now, else the
    /// first. `None` while it dials no paired hub.
    pub fn node_page(&self) -> Result<Option<String>, NodeError> {
        let pins = self.control.dialer.store.pins()?;
        let status = self.control.status();
        let dialed: Vec<&HubPin> = self
            .hubs
            .iter()
            .filter_map(|hub| match hub {
                Hub::Paired { id, .. } => pins.iter().find(|pin| pin.id == *id),
                #[cfg(unix)]
                Hub::Local(_) | Hub::Node(_) => None,
            })
            .collect();
        let linked = |pin: &&&HubPin| {
            status
                .hubs
                .iter()
                .any(|hub| hub.id == pin.id && hub.phase == LinkPhase::Connected)
        };
        let chosen = dialed
            .iter()
            .find(|pin| pin.management == Management::Managing)
            .or_else(|| dialed.iter().find(linked))
            .or_else(|| dialed.first());
        chosen
            .map(|pin| node_page(&pin.url, &self.control.node_key()))
            .transpose()
    }
}

#[cfg(unix)]
async fn restart(State(controls): State<NodeControls>) -> Response {
    accepted(move || controls.restart_for(SOCKET_SOURCE)).await
}

#[cfg(unix)]
async fn shutdown(State(controls): State<NodeControls>) -> StatusCode {
    tracing::info!(source = SOCKET_SOURCE, "stop requested");
    controls.stop.cancel();
    StatusCode::ACCEPTED
}

/// The page of node `node` in the web UI of the hub whose link address is
/// `link`.
fn node_page(link: &str, node: &str) -> Result<String, NodeError> {
    let mut page =
        Url::parse(link).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let scheme = match page.scheme() {
        SECURE_LINK_SCHEME => SECURE_PAGE_SCHEME,
        _ => PAGE_SCHEME,
    };
    page.set_scheme(scheme)
        .map_err(|()| io::Error::new(io::ErrorKind::InvalidData, link))?;
    page.set_path(&format!("{NODE_PAGE_PATH}{node}"));
    page.set_query(None);
    page.set_fragment(None);
    Ok(page.into())
}

/// How the link to each of `hubs` stands now.
pub(super) fn hub_rows(control: &LinkedControl, hubs: &[Hub]) -> Vec<HubRow> {
    let status = control.status();
    hubs.iter()
        .map(|hub| {
            let id = hub_id(hub);
            let linked = status.hubs.iter().find(|status| status.id == id);
            HubRow {
                name: hub.name().to_owned(),
                phase: linked.map_or(LinkPhase::Connecting, |linked| linked.phase.clone()),
                path: linked.and_then(|linked| linked.path),
            }
        })
        .collect()
}

/// Shows on the node's block how the link to each of `hubs` stands, each
/// time one of them or the links' policy `changes`, until `stop`.
pub(super) async fn follow_hubs(
    control: LinkedControl,
    hubs: Vec<Hub>,
    mut changes: LinkWatch,
    stop: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            () = stop.cancelled() => return,
            changed = changes.changed() => if !changed {
                return;
            },
        }
        console::node_hubs(hub_rows(&control, &hubs));
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::{NODE_PAGE_PATH, node_page};

    const NODE: &str = "nd_7f3a";

    #[test_case("ws://192.168.1.5:22837/link", "http://192.168.1.5:22837" ; "direct")]
    #[test_case("wss://quiet-otter.eu.d.caudra.net/link", "https://quiet-otter.eu.d.caudra.net" ; "connect")]
    #[test_case("ws://[fd12::1]:22837/link?x=1#y", "http://[fd12::1]:22837" ; "query_and_fragment_dropped")]
    fn the_node_page_is_on_the_hubs_web_ui(link: &str, web_ui: &str) {
        assert_eq!(
            node_page(link, NODE).unwrap(),
            format!("{web_ui}{NODE_PAGE_PATH}{NODE}")
        );
    }
}
