//! A linked process asks its hub what it may attach to on a `native` channel that names no
//! session. A process without the `tui` grant is refused. One with it hears the hub's own
//! sessions and those other granted processes announced, by node. It never hears one a private
//! lease in the hub's state hides, one a process holds while paused or after its link ended,
//! one a node without the grant holds, or one it holds itself.

use std::sync::Arc;

use caudra_agent::native::{
    NATIVE_PROTOCOL_VERSION, WireDirectory, WireDirectoryNode, WireDirectorySession,
};
use caudra_link::control::{Counter, Message, Policy};
use caudra_link::{ChannelKind, CloseCode, LinkError, OpenHeader};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionLease;
use tempfile::TempDir;
use test_case::test_case;
use tokio::time;

use super::native::Echo;
use super::relay::Process;
use super::{POLL, WAIT, link_hub};
use crate::link::LinkHub;
use crate::link::channels::{NodeSession, SessionSource};
use crate::link::directory::read_directory;
use crate::link::registry::{DEFAULT_LABEL, node_id};
use crate::test_server::private_dir;

const CONTROLLER: &str = "controller";
const REQUEST: &str = "request";
const TITLE: &str = "the hub's own work";
const POLICY_REVISION: u64 = 1;
const NEVER_ANSWERED: &str = "the hub never answered what the process may attach to";
const NEVER_OFFLINE: &str = "the hub never heard the holder's link end";
const LISTED_REFUSED: &str = "the hub listed what it should refuse";

/// Why the hub leaves a session another process announced out of what it lists.
#[derive(Clone, Copy)]
enum Unlisted {
    Ungranted,
    Private,
    Paused,
    Offline,
    AskersOwn,
    LeasedPrivate,
}

/// The sessions the hub's own host shows, each titled.
struct Titled(Vec<SessionId>);

impl SessionSource for Titled {
    fn sessions(&self) -> Vec<NodeSession> {
        self.0
            .iter()
            .map(|&id| NodeSession {
                id,
                title: TITLE.to_owned(),
                project: String::new(),
                activity: None,
            })
            .collect()
    }
}

/// A hub whose own host shows `shown`.
fn hub_showing(shown: &[SessionId]) -> (Arc<LinkHub>, TempDir) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    hub.host_natively(Arc::new(Echo::default()), Arc::new(Titled(shown.to_vec())));
    (hub, state)
}

/// Tells the hub `process`'s remote control is paused when `paused`, and running otherwise.
fn share_policy(process: &Process, paused: bool) {
    process
        .link
        .control()
        .send(Message::Policy(Policy {
            revision: Counter(POLICY_REVISION),
            paused,
            ..Policy::default()
        }))
        .unwrap();
}

/// Links a process the hub granted `tui` when `granted`, whose remote control runs unless
/// `paused`.
async fn holder(hub: &Arc<LinkHub>, granted: bool, paused: bool) -> Process {
    let process = if granted {
        Process::granted(hub).await
    } else {
        Process::link(hub).await
    };
    share_policy(&process, paused);
    process
}

async fn listed(process: &Process) -> Result<WireDirectory, LinkError> {
    time::timeout(WAIT, read_directory(&process.link, CONTROLLER))
        .await
        .expect(NEVER_ANSWERED)
}

fn own_node(hub: &LinkHub, shown: SessionId) -> WireDirectoryNode {
    WireDirectoryNode {
        node: node_id(hub.acceptor.identity()),
        label: None,
        sessions: vec![WireDirectorySession {
            session: shown,
            title: TITLE.to_owned(),
            state: None,
        }],
    }
}

/// Waits until the hub no longer routes `session` to the process of node `key` that held it.
async fn offline(hub: &LinkHub, key: &str, session: SessionId) {
    time::timeout(WAIT, async {
        while hub
            .linked()
            .get(key)
            .is_some_and(|node| node.holder(session).is_some())
        {
            time::sleep(POLL).await;
        }
    })
    .await
    .expect(NEVER_OFFLINE);
}

fn refusal(listed: Result<WireDirectory, LinkError>) -> CloseCode {
    match listed {
        Ok(directory) => panic!("{LISTED_REFUSED}: {directory:?}"),
        Err(error) => error.close_code(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_granted_process_hears_the_hubs_sessions_and_each_announced_one_by_node() {
    let shown = SessionId::generate();
    let (hub, _state) = hub_showing(&[shown]);
    let holder = holder(&hub, true, false).await;
    let held = SessionId::generate();
    holder.announce(&hub, held).await;
    let asker = Process::granted(&hub).await;

    let directory = listed(&asker).await.unwrap();

    let holders = WireDirectoryNode {
        node: holder.key.clone(),
        label: Some(DEFAULT_LABEL.to_owned()),
        sessions: vec![WireDirectorySession {
            session: held,
            title: String::new(),
            state: None,
        }],
    };
    assert_eq!(directory.nodes, [own_node(&hub, shown), holders]);
}

#[test_case(Unlisted::Ungranted ; "held_by_a_node_without_the_tui_grant")]
#[test_case(Unlisted::Private ; "hidden_by_a_private_lease")]
#[test_case(Unlisted::Paused ; "held_while_remote_control_is_paused")]
#[test_case(Unlisted::Offline ; "held_by_a_process_whose_link_ended")]
#[test_case(Unlisted::AskersOwn ; "held_by_the_asking_process")]
#[test_case(Unlisted::LeasedPrivate ; "announced_then_hidden_by_a_private_lease")]
#[tokio::test(flavor = "multi_thread")]
async fn a_session_is_left_out(unlisted: Unlisted) {
    let (shown, held) = (SessionId::generate(), SessionId::generate());
    let (hub, state) = match unlisted {
        Unlisted::Private => hub_showing(&[shown, held]),
        _ => hub_showing(&[shown]),
    };
    let asker = Process::granted(&hub).await;
    share_policy(&asker, false);
    let other = match unlisted {
        Unlisted::Private | Unlisted::AskersOwn => None,
        Unlisted::Ungranted => Some(holder(&hub, false, false).await),
        Unlisted::Paused => Some(holder(&hub, true, true).await),
        Unlisted::Offline | Unlisted::LeasedPrivate => Some(holder(&hub, true, false).await),
    };
    if !matches!(unlisted, Unlisted::Private) {
        other.as_ref().unwrap_or(&asker).announce(&hub, held).await;
    }
    let _lease = matches!(unlisted, Unlisted::Private | Unlisted::LeasedPrivate).then(|| {
        SessionLease::acquire_private(
            &StateDir::from_path(state.path().canonicalize().unwrap()),
            held,
            true,
        )
        .unwrap()
    });
    if let (Unlisted::Offline, Some(other)) = (unlisted, &other) {
        other.lose();
        offline(&hub, &other.key, held).await;
    }

    let directory = listed(&asker).await.unwrap();

    assert_eq!(directory.nodes, [own_node(&hub, shown)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_process_without_the_tui_grant_is_refused() {
    let (hub, _state) = hub_showing(&[SessionId::generate()]);
    let asker = Process::link(&hub).await;

    assert_eq!(refusal(listed(&asker).await), CloseCode::PolicyDenied);
}

#[test_case(None ; "none")]
#[test_case(Some(NATIVE_PROTOCOL_VERSION + 1) ; "a_later_one")]
#[tokio::test(flavor = "multi_thread")]
async fn a_mismatched_native_version_is_refused(native_version: Option<u32>) {
    let (hub, _state) = hub_showing(&[SessionId::generate()]);
    let asker = Process::granted(&hub).await;
    let header = OpenHeader {
        native_version,
        ..OpenHeader::new(ChannelKind::Native, REQUEST.into(), CONTROLLER.into())
    };

    let opened = time::timeout(WAIT, asker.link.open(header))
        .await
        .expect(NEVER_ANSWERED);

    assert_eq!(
        opened.err().map(|error| error.close_code()),
        Some(CloseCode::VersionMismatch)
    );
}
