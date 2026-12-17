//! A process that serves no hub, as `--print`, an SDK session, or `caudra
//! acp` run alone, links to the hub that holds its machine's mail over a
//! link that carries only mail: the hub opens nothing on it, lists no node
//! for it, and routes nothing else through it.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use caudra_agent::peers::{NO_HUB, PeerHost, PeerSession, RequestIdentity, STATUS_QUEUED};
use caudra_config::{LinkConfig, LinkService};
use caudra_link::CloseCode;
use caudra_link::control::Policy;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use futures_lite::future::block_on;
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;

use super::headless::{parts, state_dir};
use super::mail::{Machine, REQUEST, TEXT, listed, messaging, register, routing_mail};
use super::relay::{Process, hub_hosting};
use super::{HUB_LABEL, INSTANCES_FIELD, ONLINE_FIELD, Rig, eventually};
use crate::link::dial::LinkStore;
use crate::link::headless::{LinkedProcess, NodeParts, pair_hub};
use crate::link::mail::mail_only_policy;
use crate::link::mail_client::FIRST_TRY_WAIT;
use crate::link::{LimitsChange, MailLink, change_limits};
use crate::test_server::{TestServer, private_dir};

const NOT_LINKED: &str = "the process found no hub to link to";
const KEPT_MAIL_LINK: &str = "the process kept its mail link";

/// A messaging host with one session in `workspace`.
struct Messenger {
    host: PeerHost,
    session: PeerSession,
    _peers: TempDir,
}

impl Messenger {
    fn new(workspace: &Path) -> Self {
        let peers = private_dir();
        let host =
            PeerHost::unlinked_in(peers.path().canonicalize().unwrap(), Arc::default()).unwrap();
        let session = register(&host, workspace, None);
        Self {
            host,
            session,
            _peers: peers,
        }
    }

    fn link(&self, state: &StateDir, link: &LinkConfig) -> MailLink {
        MailLink::start(state, link, &self.host).expect(NOT_LINKED)
    }

    /// Sends to `peer` once this session lists it, and `peer` back once it
    /// lists this one, answering both statuses.
    fn exchange(&self, peer: &PeerSession) -> [String; 2] {
        let there = listed(&self.session, peer.session_id()).target;
        let back = listed(peer, self.session.session_id()).target;
        let sent =
            block_on(
                self.session
                    .send(&there, TEXT, None, RequestIdentity::Call(REQUEST.into())),
            )
            .unwrap();
        let answered =
            block_on(peer.send(&back, TEXT, None, RequestIdentity::Call(REQUEST.into()))).unwrap();
        [sent.status, answered.status]
    }
}

fn paired_only() -> LinkConfig {
    LinkConfig {
        auto_local: false,
        ..LinkConfig::default()
    }
}

#[test_case(true, Ok(()); "carrying_channels")]
#[test_case(false, Err(CloseCode::PolicyDenied); "mail_only")]
#[tokio::test(flavor = "multi_thread")]
async fn only_a_link_that_carries_channels_opens_a_session(
    channels: bool,
    expected: Result<(), CloseCode>,
) {
    let shown = SessionId::generate();
    let (hub, host, state) = hub_hosting(shown);
    let policy = if channels {
        Policy::default()
    } else {
        mail_only_policy()
    };
    let opener = Process::sharing_under(&hub, &state, policy).await;

    let opened = opener
        .open(&hub.acceptor.identity().node_id().to_string(), shown)
        .await;

    assert_eq!(
        opened.map(drop).map_err(|error| error.close_code()),
        expected
    );
    assert_eq!(host.joined().is_empty(), !channels);
}

#[test]
fn a_process_and_a_tui_message_each_other_through_their_local_server() {
    let rig = Rig::around(TestServer::start_claimed_with_access(messaging(None)));
    let workspace = private_dir();
    let tui = Messenger::new(workspace.path());
    let store = LinkStore::open(rig.hub.state_dir.persistent_path()).unwrap();
    let id = store.identity().public().node_id().to_string();
    let root = private_dir();
    let _tui_link = LinkedProcess::tui(
        store,
        NodeParts {
            peer_host: Some(tui.host.clone()),
            ..parts(
                &rig.hub.state_dir,
                root.path(),
                LinkService::ALL.into(),
                true,
            )
        },
    )
    .unwrap();
    rig.until_online(&id, true);
    let process = Messenger::new(workspace.path());
    let _link = process.link(&rig.hub.state_dir, &LinkConfig::default());

    assert_eq!(
        process.exchange(&tui.session),
        [STATUS_QUEUED, STATUS_QUEUED]
    );
}

#[test]
fn a_session_holder_waits_for_serve_even_with_a_paired_hub() {
    let paired = routing_mail(None);
    let (state, workspace) = (private_dir(), private_dir());
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &paired.invite(), Some(HUB_LABEL), true).unwrap();
    let holder = Messenger::new(workspace.path());
    let _link = MailLink::for_session_holder(&state_dir(&state), &holder.host).expect(NOT_LINKED);
    let before = block_on(holder.session.list()).map(drop);
    let server = Messenger::new(workspace.path());

    let local = Rig::around(TestServer::start_claimed_in(
        state,
        messaging(Some(server.host.clone())),
    ));

    assert_eq!(before, Err(NO_HUB.to_owned()));
    assert_eq!(
        holder.exchange(&server.session),
        [STATUS_QUEUED, STATUS_QUEUED]
    );
    assert!(
        local
            .node(&store.identity().public().node_id().to_string())
            .is_none()
    );
}

#[test]
fn a_tui_without_a_node_mails_no_paired_hub_until_a_server_of_its_own_state_runs() {
    let rig = routing_mail(None);
    let (state, workspace, root) = (private_dir(), private_dir(), private_dir());
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let tui = Messenger::new(workspace.path());
    let _tui_link = LinkedProcess::tui(
        store,
        NodeParts {
            peer_host: Some(tui.host.clone()),
            ..parts(
                &state_dir(&state),
                root.path(),
                LinkService::ALL.into(),
                true,
            )
        },
    )
    .unwrap();
    let before = block_on(tui.session.list()).map(drop);
    let server = Messenger::new(workspace.path());

    let _own = Rig::around(TestServer::start_claimed_in(
        state,
        messaging(Some(server.host.clone())),
    ));

    assert_eq!(before, Err(NO_HUB.to_owned()));
    assert_eq!(
        tui.exchange(&server.session),
        [STATUS_QUEUED, STATUS_QUEUED]
    );
}

#[test_case(paired_only(); "linking_to_paired_hubs_only")]
#[test_case(LinkConfig::default(); "while_no_server_of_its_own_runs")]
fn a_process_messages_through_its_paired_hub_without_showing_as_a_node(link: LinkConfig) {
    let rig = routing_mail(None);
    let machine = Machine::linked(&rig);
    let in_tui = machine.register(None);
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
    let workspace = private_dir();
    let process = Messenger::new(workspace.path());
    let _link = process.link(&state_dir(&state), &link);

    let statuses = process.exchange(&in_tui);

    assert_eq!(statuses, [STATUS_QUEUED, STATUS_QUEUED]);
    let node = rig
        .node(&store.identity().public().node_id().to_string())
        .unwrap();
    assert_eq!(
        (&node[ONLINE_FIELD], &node[INSTANCES_FIELD]),
        (&json!(false), &json!([]))
    );
}

#[test]
fn a_process_drops_its_mail_link_while_the_limits_leave_out_mail() {
    let rig = routing_mail(None);
    let machine = Machine::linked(&rig);
    let in_tui = machine.register(None);
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), false).unwrap();
    let workspace = private_dir();
    let process = Messenger::new(workspace.path());
    let _link = process.link(&state_dir(&state), &paired_only());
    let limit_services = |services: BTreeSet<LinkService>| {
        let change = LimitsChange {
            services: Some(services),
            ..LimitsChange::default()
        };
        change_limits(&store, change).unwrap();
    };
    assert_eq!(process.exchange(&in_tui), [STATUS_QUEUED, STATUS_QUEUED]);

    limit_services(BTreeSet::new());
    eventually(KEPT_MAIL_LINK, || {
        block_on(process.session.list()).map(drop) == Err(NO_HUB.to_owned())
    });
    limit_services(BTreeSet::from([LinkService::Mail]));

    assert_eq!(process.exchange(&in_tui), [STATUS_QUEUED, STATUS_QUEUED]);
}

#[test]
fn a_mail_link_turned_off_drops_its_link_until_turned_on() {
    let rig = routing_mail(None);
    let machine = Machine::linked(&rig);
    let in_tui = machine.register(None);
    let state = private_dir();
    let store = LinkStore::open(state.path()).unwrap();
    pair_hub(&store, &rig.invite(), Some(HUB_LABEL), false).unwrap();
    let workspace = private_dir();
    let process = Messenger::new(workspace.path());
    let link = process.link(&state_dir(&state), &paired_only());
    assert_eq!(process.exchange(&in_tui), [STATUS_QUEUED, STATUS_QUEUED]);

    link.set_enabled(false).unwrap();
    eventually(KEPT_MAIL_LINK, || {
        block_on(process.session.list()).map(drop) == Err(NO_HUB.to_owned())
    });
    link.set_enabled(true).unwrap();

    assert_eq!(process.exchange(&in_tui), [STATUS_QUEUED, STATUS_QUEUED]);
}

#[test]
fn a_process_takes_up_a_server_started_after_it() {
    let (state, workspace) = (private_dir(), private_dir());
    let process = Messenger::new(workspace.path());
    let _link = process.link(&state_dir(&state), &LinkConfig::default());
    let before = block_on(process.session.list()).map(drop);
    let server = Messenger::new(workspace.path());

    let _rig = Rig::around(TestServer::start_claimed_in(
        state,
        messaging(Some(server.host.clone())),
    ));

    assert_eq!(before, Err(NO_HUB.to_owned()));
    assert_eq!(
        process.exchange(&server.session),
        [STATUS_QUEUED, STATUS_QUEUED]
    );
}

#[test_case(true; "server_not_running")]
#[test_case(false; "nothing_paired")]
fn a_process_with_no_hub_starts_at_once_and_has_none(auto_local: bool) {
    let (state, workspace) = (private_dir(), private_dir());
    let process = Messenger::new(workspace.path());
    let link = LinkConfig {
        auto_local,
        ..LinkConfig::default()
    };

    let started = Instant::now();
    let linked = MailLink::start(&state_dir(&state), &link, &process.host);
    let waited = started.elapsed();

    assert_eq!(linked.is_some(), auto_local);
    assert!(waited < FIRST_TRY_WAIT, "{waited:?}");
    assert_eq!(
        block_on(process.session.list()).map(drop),
        Err(NO_HUB.to_owned())
    );
}
