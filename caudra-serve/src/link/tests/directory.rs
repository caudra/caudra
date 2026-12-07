//! A linked process asks its hub what it may attach to on a `native` channel that names no
//! session. A process of a paired node is refused. One sharing the hub's state hears the hub's
//! own sessions and those every linked process announced, by node. It never hears one a private
//! lease in the hub's state hides, one a process holds while paused or after its link ended, or
//! one it holds itself, or one of a node the hub does not grant the `sessions` scope.

use std::collections::BTreeSet;
use std::sync::Arc;

use caudra_agent::native::{
    NATIVE_PROTOCOL_VERSION, WireDirectory, WireDirectoryNode, WireDirectorySession,
};
use caudra_link::control::{Counter, Message, Policy};
use caudra_link::{ChannelKind, CloseCode, LinkError, OpenHeader};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{SessionLease, SessionName};
use tempfile::TempDir;
use test_case::test_case;
use tokio::time;

use super::native::Echo;
use super::relay::Process;
use super::{POLL, WAIT, link_hub};
use crate::access::Scope;
use crate::link::LinkHub;
use crate::link::channels::{NodeSession, SessionSource};
use crate::link::directory::read_directory;
use crate::link::registry::DEFAULT_LABEL;
use crate::test_server::private_dir;

const CONTROLLER: &str = "controller";
const REQUEST: &str = "request";
const TITLE: &str = "the hub's own work";
const HELD_TITLE: &str = "the holder's work";
const OTHER_HELD_TITLE: &str = "another holder's work";
const PROMPT_LINE: &str = "why does the holder's test fail";
const PLACEHOLDER: &str = "New session";
const POLICY_REVISION: u64 = 1;
const NEVER_ANSWERED: &str = "the hub never answered what the process may attach to";
const NEVER_OFFLINE: &str = "the hub never heard the holder's link end";
const LISTED_REFUSED: &str = "the hub listed what it should refuse";

/// Why the hub leaves a session another process announced out of what it lists.
#[derive(Clone, Copy)]
enum Unlisted {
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
                name: SessionName::Title(TITLE.to_owned()),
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

/// Links a process of a paired node, whose remote control runs unless `paused`.
async fn holder(hub: &Arc<LinkHub>, paused: bool) -> Process {
    let process = Process::link(hub).await;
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
        node: hub.acceptor.identity().node_id().to_string(),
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
async fn a_local_asker_hears_the_hubs_sessions_and_a_remote_holders_by_node() {
    let shown = SessionId::generate();
    let (hub, state) = hub_showing(&[shown]);
    let holder = holder(&hub, false).await;
    let held = SessionId::generate();
    holder.announce(&hub, held).await;
    let asker = Process::sharing(&hub, &state).await;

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

/// What a holder announced names its session in what the hub lists and in its pushes.
#[test_case("", None, "", SessionName::Untitled ; "untitled")]
#[test_case(PLACEHOLDER, None, "", SessionName::Untitled ; "the_placeholder")]
#[test_case(HELD_TITLE, None, HELD_TITLE, SessionName::Title(HELD_TITLE.into()) ; "titled")]
#[test_case("", Some(PROMPT_LINE), PROMPT_LINE, SessionName::Prompt(PROMPT_LINE.into()) ; "named_by_its_first_prompt")]
#[tokio::test(flavor = "multi_thread")]
async fn an_announced_title_names_the_session(
    title: &str,
    prompt: Option<&str>,
    listed_title: &str,
    pushed: SessionName,
) {
    let (hub, state) = hub_showing(&[]);
    let holder = holder(&hub, false).await;
    let held = SessionId::generate();
    holder.announce_titled(&hub, held, title, prompt).await;
    let asker = Process::sharing(&hub, &state).await;

    let directory = listed(&asker).await.unwrap();

    let holders = WireDirectoryNode {
        node: holder.key.clone(),
        label: Some(DEFAULT_LABEL.to_owned()),
        sessions: vec![WireDirectorySession {
            session: held,
            title: listed_title.to_owned(),
            state: None,
        }],
    };
    assert_eq!(directory.nodes, [holders]);
    assert_eq!(hub.session_title(&holder.key, held), pushed);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_nodes_announcing_one_session_are_each_listed_with_their_own_title() {
    let (hub, state) = hub_showing(&[]);
    let (first, second) = (holder(&hub, false).await, holder(&hub, false).await);
    let held = SessionId::generate();
    first.announce_titled(&hub, held, HELD_TITLE, None).await;
    second
        .announce_titled(&hub, held, OTHER_HELD_TITLE, None)
        .await;
    let asker = Process::sharing(&hub, &state).await;

    let directory = listed(&asker).await.unwrap();

    let titles: Vec<(&str, &str)> = directory
        .nodes
        .iter()
        .flat_map(|node| {
            node.sessions
                .iter()
                .map(|session| (node.node.as_str(), session.title.as_str()))
        })
        .collect();
    let mut expected = vec![
        (first.key.as_str(), HELD_TITLE),
        (second.key.as_str(), OTHER_HELD_TITLE),
    ];
    expected.sort_unstable();
    assert_eq!(titles, expected);
}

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
    let asker = Process::sharing(&hub, &state).await;
    share_policy(&asker, false);
    let other = match unlisted {
        Unlisted::Private | Unlisted::AskersOwn => None,
        Unlisted::Paused => Some(holder(&hub, true).await),
        Unlisted::Offline | Unlisted::LeasedPrivate => Some(holder(&hub, false).await),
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
async fn a_node_the_hub_does_not_grant_sessions_is_left_out() {
    let shown = SessionId::generate();
    let (hub, state) = hub_showing(&[shown]);
    let first = holder(&hub, false).await;
    hub.change(&first.key, None, Some(BTreeSet::from([Scope::Mail])))
        .await
        .unwrap();
    let relinked = first.relinked(&hub, Policy::default()).await;
    share_policy(&relinked, false);
    relinked.announce(&hub, SessionId::generate()).await;
    let asker = Process::sharing(&hub, &state).await;

    let directory = listed(&asker).await.unwrap();

    assert_eq!(directory.nodes, [own_node(&hub, shown)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remote_process_is_refused_the_directory() {
    let (hub, _state) = hub_showing(&[SessionId::generate()]);
    let asker = Process::link(&hub).await;

    assert_eq!(refusal(listed(&asker).await), CloseCode::PolicyDenied);
}

#[test_case(None ; "none")]
#[test_case(Some(NATIVE_PROTOCOL_VERSION + 1) ; "a_later_one")]
#[tokio::test(flavor = "multi_thread")]
async fn a_mismatched_native_version_is_refused(native_version: Option<u32>) {
    let (hub, state) = hub_showing(&[SessionId::generate()]);
    let asker = Process::sharing(&hub, &state).await;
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
