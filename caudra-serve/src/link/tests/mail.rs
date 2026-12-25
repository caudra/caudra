//! Mail between the messaging sessions of linked processes. A process opens
//! one `mail` channel to the hub that holds its machine's mail, which routes
//! it as the node the link authenticated, with the server's own sessions as
//! one more endpoint. Mail to an alias whose process is not linked waits at
//! the hub until it links again.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use caudra_agent::AgentMode;
use caudra_agent::peers::hub::{
    CONTROL_NOT_GRANTED, MailStore, NewMail, QUEUED_AT_HUB, STALE_REVISION, SqliteMailStore,
};
use caudra_agent::peers::mail::{
    CommandAnswer, LogChannel, MailActor, MailCommand, MailFrame, read_frame, write_frame,
};
use caudra_agent::peers::{
    NO_HUB, PeerDescriptor, PeerHost, PeerInfo, PeerSession, RequestIdentity, STATUS_QUEUED,
    handle_address,
};
use caudra_config::{InboundPolicy, LinkConfig, LinkService, MessagingConfig};
use caudra_link::control::{Counter, MAIL_ACTOR_FEATURE, Policy, ProcessKind};
use caudra_link::identity::random_id;
use caudra_link::{
    AddressKind, Channel, ChannelKind, CloseCode, HubAddress, HubTrust, Link, LinkError,
    LinkOptions, OpenHeader,
};
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{PermissionMode, StoredPeerControls};
use caudra_storage::spaces::GENERAL;
use futures_lite::AsyncWriteExt;
use futures_lite::future::block_on;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::time;

use super::headless::{parts, state_dir};
use super::relay::{Paired, Process, ended, refusal};
use super::{
    FIRST_EPOCH, HUB_LABEL, LABEL_FIELD, Rig, SCOPES_FIELD, WAIT, WEBSOCKET_SCHEME, eventually,
    link_hub,
};
use crate::access::Scope;
use crate::link::api::node_path;
use crate::link::dial::LinkStore;
use crate::link::headless::{LinkedProcess, NodeParts, pair_hub};
use crate::link::mail::MAX_MAIL_CHANNELS_PER_LINK;
use crate::link::mail_client::{HUB_BEFORE_SPACES, command_over, mail_only_options};
use crate::link::{LINK_PATH, LinkHub, hello as link_hello, mail_command};
use crate::test_server::{TestServer, private_dir};
use crate::{Access, Messaging};

const CONTROLLER: &str = "controller";
/// A host token as a [`PeerHost`] says it in its hello.
const HOST_TOKEN: &str = "0123456789abcdef0123456789abcdef";
const SESSION_NAME: &str = "reviewer";
const ALIAS: &str = "peer_builder";
const TOPIC: &str = "builder";
pub(super) const TEXT: &str = "the nightly build failed";
pub(super) const REQUEST: &str = "nightly-failure";
const NEVER_ANSWERED: &str = "the hub never answered the mail channel";
const NEVER_WELCOMED: &str = "the hub never welcomed the mail channel";
const NEVER_LISTED: &str = "the hub never listed the recipient";
const STILL_LISTED: &str = "the hub still lists the unlinked recipient";
const NEVER_PINNED: &str = "the hub never pinned the recipient's alias";
const NEVER_DELIVERED: &str = "the hub never delivered the queued mail";
const NEVER_QUEUED: &str = "the recipient queued no message to claim";
const NEVER_FREED: &str = "a closed mail channel never left its slot to the next";
const NEVER_READ: &str = "the hub read no command";
const COMMAND_ID: u64 = 1;
/// Longer than the five minutes a sender may retry a message.
const QUEUED_FOR: Duration = Duration::from_secs(10 * 60);
const ISSUED_FIELD: &str = "issued_ms";
const PARTICIPANTS_PATH: &str = "/api/messaging/participants?after=";
const MEMBERSHIP_PATH: &str = "/api/messaging/membership";
const PARTICIPANTS_FIELD: &str = "participants";
const SESSION_FIELD: &str = "session";
const INSTANCE_FIELD: &str = "instance";
const REVISION_FIELD: &str = "revision";
const CONTROL_FIELD: &str = "control";
const TOPICS_FIELD: &str = "topics";
const CHANGED_FIELD: &str = "changed";
const SAVED_FIELD: &str = "saved";
const DETAIL_FIELD: &str = "detail";
const ACTION_FIELD: &str = "action";
const VALUE_FIELD: &str = "value";
const SUBSCRIBE: &str = "subscribe";
const PATTERN: &str = "ci.*";
/// What a change to a session that keeps no record answers it saved.
const EPHEMERAL: &str = "ephemeral";
const NEVER_PARTICIPATED: &str = "the hub never listed the session as a participant";
const NEVER_REVISED: &str = "the hub never listed the session's new memberships";

fn mail_policy(services: &[LinkService]) -> Policy {
    Policy {
        services: services
            .iter()
            .map(|service| service.name().to_owned())
            .collect(),
        ..Policy::default()
    }
}

/// A hub that routes mail when `routes` says so.
fn mail_hub(routes: bool) -> (Arc<LinkHub>, TempDir) {
    let state = private_dir();
    let hub = Arc::new(link_hub(&state.path().canonicalize().unwrap()));
    if routes {
        hub.route_mail(&MessagingConfig::default());
    }
    (hub, state)
}

async fn open_mail(process: &Process) -> Result<Channel, LinkError> {
    let header = OpenHeader::new(
        ChannelKind::Mail,
        random_id().unwrap().to_string(),
        CONTROLLER.to_owned(),
    );
    time::timeout(WAIT, process.link.open(header))
        .await
        .expect(NEVER_ANSWERED)
}

/// Says hello on `channel`, and answers the node the hub's welcome names.
async fn welcomed(channel: &mut Channel) -> String {
    welcomed_as(channel, HOST_TOKEN).await
}

/// [`welcomed`] for the host whose token is `host`.
async fn welcomed_as(channel: &mut Channel, host: &str) -> String {
    write_frame(
        channel,
        &MailFrame::Hello {
            host: host.to_owned(),
        },
    )
    .await
    .unwrap();
    match time::timeout(WAIT, read_frame(channel))
        .await
        .expect(NEVER_WELCOMED)
        .unwrap()
    {
        Some(MailFrame::Welcome { node, .. }) => node,
        other => panic!("{NEVER_WELCOMED}: {other:?}"),
    }
}

fn hello() -> MailFrame {
    MailFrame::Hello {
        host: HOST_TOKEN.to_owned(),
    }
}

#[test_case(true; "publish")]
#[test_case(false; "read_history")]
#[tokio::test(flavor = "multi_thread")]
async fn linked_commands_have_hub_history(publish: bool) {
    let (hub, _state) = mail_hub(true);
    let process = Process::link_under(&hub, mail_policy(&[LinkService::Mail])).await;
    let mut channel = open_mail(&process).await.unwrap();
    welcomed(&mut channel).await;
    let command = if publish {
        MailCommand::Publish {
            topic: TOPIC.to_owned(),
            text: TEXT.to_owned(),
            from: CONTROLLER.to_owned(),
            key: None,
            quiet: false,
        }
    } else {
        MailCommand::Log {
            channel: LogChannel::All,
            limit: 1,
        }
    };
    write_frame(
        &mut channel,
        &MailFrame::Command {
            id: COMMAND_ID,
            command: Box::new(command),
        },
    )
    .await
    .unwrap();
    let frame = time::timeout(WAIT, read_frame(&mut channel))
        .await
        .expect(NEVER_ANSWERED)
        .unwrap();
    let Some(MailFrame::Answer { id, answer }) = frame else {
        panic!("{NEVER_ANSWERED}: {frame:?}");
    };
    assert_eq!(id, COMMAND_ID);
    if publish {
        assert!(
            matches!(*answer, CommandAnswer::Receipt { .. }),
            "{answer:?}"
        );
    } else {
        assert!(matches!(*answer, CommandAnswer::Log { .. }), "{answer:?}");
    }
}

/// A host token unlike every other `index` names, as a [`PeerHost`] of its
/// own says it.
fn host_token(index: usize) -> String {
    format!("{index:032x}")
}

/// A link holds as many mail channels at once as one node opens for itself
/// and for each TUI it carries, each welcomed as the link's node, and a
/// channel that closes leaves its slot to the next.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_serves_mail_channels_up_to_its_limit_and_frees_a_closed_ones_slot() {
    let (hub, _state) = mail_hub(true);
    let process = Process::link_under(&hub, mail_policy(&[LinkService::Mail])).await;
    let mut channels = Vec::new();
    let mut welcomes = Vec::new();
    for index in 0..MAX_MAIL_CHANNELS_PER_LINK {
        let mut channel = open_mail(&process).await.unwrap();
        welcomes.push(welcomed_as(&mut channel, &host_token(index)).await);
        channels.push(channel);
    }

    let over = open_mail(&process).await;
    let mut closed = channels.pop().unwrap();
    closed.close().await.unwrap();
    let reopened = time::timeout(WAIT, async {
        loop {
            if let Ok(channel) = open_mail(&process).await {
                break channel;
            }
        }
    })
    .await;

    assert!(
        welcomes.iter().all(|node| *node == process.key),
        "{welcomes:?}"
    );
    assert_eq!(refusal(over), CloseCode::PolicyDenied);
    let mut reopened = reopened.expect(NEVER_FREED);
    assert_eq!(
        welcomed_as(&mut reopened, &host_token(MAX_MAIL_CHANNELS_PER_LINK)).await,
        process.key
    );
}

#[test_case(true, &[Scope::Sessions, Scope::MailWake]; "node_lacks_the_mail_scope")]
#[test_case(false, &Scope::ALL; "hub_routes_no_mail")]
#[tokio::test(flavor = "multi_thread")]
async fn a_mail_channel_needs_the_scope_and_a_routing_hub(routes: bool, scopes: &[Scope]) {
    let (hub, _state) = mail_hub(routes);
    let paired = Process::link_under(&hub, mail_policy(&[LinkService::Mail])).await;
    let granted = scopes.iter().copied().collect();
    hub.change(&paired.key, None, Some(granted))
        .await
        .unwrap()
        .unwrap();
    let process = paired
        .relinked(&hub, mail_policy(&[LinkService::Mail]))
        .await;

    assert_eq!(refusal(open_mail(&process).await), CloseCode::PolicyDenied);
}

/// A grant that takes a scope away ends the node's link, and the mail
/// channel open on it.
#[tokio::test(flavor = "multi_thread")]
async fn a_narrowed_grant_ends_the_open_mail_channel() {
    let (hub, _state) = mail_hub(true);
    let process = Process::link_under(&hub, mail_policy(&[LinkService::Mail])).await;
    let mut channel = open_mail(&process).await.unwrap();
    welcomed(&mut channel).await;

    hub.change(&process.key, None, Some(BTreeSet::from([Scope::Sessions])))
        .await
        .unwrap()
        .unwrap();

    assert!(ended(&mut channel).await.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_frame_that_breaks_the_protocol_closes_the_mail_channel() {
    let (hub, _state) = mail_hub(true);
    let process = Process::link_under(&hub, mail_policy(&[LinkService::Mail])).await;
    let mut channel = open_mail(&process).await.unwrap();
    welcomed(&mut channel).await;

    write_frame(&mut channel, &hello()).await.unwrap();

    assert_eq!(ended(&mut channel).await, Some(CloseCode::ProtocolError));
}

/// A machine paired with a hub, whose node links there with messaging of
/// its own.
pub(super) struct Machine {
    pub(super) id: String,
    host: PeerHost,
    linked: Option<LinkedProcess>,
    auto_local: bool,
    state: TempDir,
    peers: TempDir,
}

impl Machine {
    pub(super) fn linked(rig: &Rig) -> Self {
        Self::linked_with(rig, false)
    }

    /// A machine whose node links to the server of its own state too when
    /// `auto_local` says so, though none runs there.
    fn linked_with(rig: &Rig, auto_local: bool) -> Self {
        let mut machine = Self::paired(rig, auto_local);
        machine.link(rig);
        machine
    }

    fn paired(rig: &Rig, auto_local: bool) -> Self {
        let state = private_dir();
        let store = LinkStore::open(state.path()).unwrap();
        pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
        let peers = private_dir();
        let host =
            PeerHost::unlinked_in(peers.path().canonicalize().unwrap(), Arc::default()).unwrap();
        Self {
            id: store.identity().public().node_id().to_string(),
            host,
            linked: None,
            auto_local,
            state,
            peers,
        }
    }

    fn link(&mut self, rig: &Rig) {
        let parts = parts(
            &state_dir(&self.state),
            self.state.path(),
            LinkService::ALL.into(),
            self.auto_local,
        );
        let store = LinkStore::open(self.state.path()).unwrap();
        let process = LinkedProcess::headless(
            store,
            NodeParts {
                peer_host: Some(self.host.clone()),
                ..parts
            },
        )
        .unwrap();
        self.linked = Some(process);
        rig.until_online(&self.id, true);
    }

    fn unlink(&mut self, rig: &Rig) {
        self.linked.take().unwrap().disconnect().unwrap();
        rig.until_online(&self.id, false);
    }

    /// Dials the hub at the address it listens on after a restart.
    pub(super) fn follow(&self, rig: &Rig) {
        follow(self.state.path(), rig);
    }

    pub(super) fn register(&self, alias: Option<&str>) -> PeerSession {
        register(&self.host, self.peers.path(), alias)
    }
}

/// Points the pin of the state at `root` to the address `rig`'s hub
/// listens on after a restart.
pub(super) fn follow(root: &Path, rig: &Rig) {
    let trust = HubTrust::open(&root.canonicalize().unwrap()).unwrap();
    let mut pin = trust.list().unwrap().pop().unwrap();
    pin.url = format!(
        "{WEBSOCKET_SCHEME}{}{LINK_PATH}",
        rig.hub.server.url().addr()
    );
    pin.addresses = vec![HubAddress {
        url: pin.url.clone(),
        kind: AddressKind::Direct,
    }];
    pin.url_kind = AddressKind::Direct;
    trust.save(&pin).unwrap();
}

pub(super) fn register(host: &PeerHost, cwd: &Path, alias: Option<&str>) -> PeerSession {
    let descriptor = PeerDescriptor {
        session_id: SessionId::generate(),
        name: SESSION_NAME.to_owned(),
        cwd: cwd.canonicalize().unwrap(),
        mode: AgentMode::Build,
        permission_mode: PermissionMode::Ask,
        inbound: InboundPolicy::Auto,
        blocked: false,
        busy: false,
    };
    let controls = StoredPeerControls {
        handle: alias.map(str::to_owned),
        ..StoredPeerControls::default()
    };
    let session = host
        .register_with_controls(descriptor, &MessagingConfig::default(), Some(controls))
        .unwrap();
    session.claim_handle().unwrap();
    session
}

/// `wanted` as the hub lists it to `session`, once it does.
pub(super) fn listed(session: &PeerSession, wanted: SessionId) -> PeerInfo {
    let mut found = None;
    eventually(NEVER_LISTED, || {
        found = listing(session, wanted);
        found.is_some()
    });
    found.unwrap()
}

pub(super) fn listing(session: &PeerSession, wanted: SessionId) -> Option<PeerInfo> {
    block_on(session.list())
        .ok()?
        .into_iter()
        .find(|peer| peer.session_id == wanted)
}

/// The node of the agent the hub pinned `alias` to, once it did.
fn pinned(rig: &Rig, alias: &str) -> String {
    let mut node = None;
    eventually(NEVER_PINNED, || {
        node = SqliteMailStore::open(&rig.hub.state_dir)
            .ok()
            .and_then(|mut store| store.pin(alias).ok().flatten())
            .map(|pin| pin.node);
        node.is_some()
    });
    node.unwrap()
}

pub(super) fn routing_mail(host: Option<PeerHost>) -> Rig {
    Rig::around(TestServer::start_with_access(messaging(host)))
}

pub(super) fn messaging(host: Option<PeerHost>) -> Access {
    Access {
        messaging: Messaging {
            host,
            config: Default::default(),
        },
        ..Access::default()
    }
}

/// The machine the message `session` claims next says its sender is on, if another.
fn claimed_machine(session: &PeerSession) -> Option<String> {
    let claim = session.claim().expect(NEVER_QUEUED);
    let machine = claim.messages()[0]
        .peer_event
        .as_ref()
        .and_then(|origin| origin.sender_machine.clone());
    claim.commit();
    machine
}

#[test_case(false; "linked_to_the_hub_alone")]
#[test_case(true; "looking_for_a_server_of_their_own_that_does_not_run")]
fn sessions_on_linked_machines_message_each_other_through_their_hub(auto_local: bool) {
    let rig = routing_mail(None);
    let sender = Machine::linked_with(&rig, auto_local);
    let recipient = Machine::linked_with(&rig, auto_local);
    let from = sender.register(None);
    let to = recipient.register(None);
    let target = listed(&from, to.session_id()).target;

    let receipt =
        block_on(from.send(&target, TEXT, None, RequestIdentity::Call(REQUEST.into()))).unwrap();

    assert_eq!(receipt.status, STATUS_QUEUED);
    assert!(to.held().is_empty());
    assert!(claimed_machine(&to).is_some());
}

#[test]
fn the_servers_own_sessions_take_mail_from_linked_machines() {
    let peers = private_dir();
    let own = PeerHost::unlinked_in(peers.path().canonicalize().unwrap(), Arc::default()).unwrap();
    let rig = routing_mail(Some(own.clone()));
    let sender = Machine::linked(&rig);
    let from = sender.register(None);
    let to = register(&own, peers.path(), None);
    let target = listed(&from, to.session_id()).target;

    let receipt =
        block_on(from.send(&target, TEXT, None, RequestIdentity::Call(REQUEST.into()))).unwrap();

    assert_eq!(receipt.status, STATUS_QUEUED);
    assert!(to.held().is_empty());
    let label = rig.node(&sender.id).unwrap()[LABEL_FIELD]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(claimed_machine(&to), Some(label));
}

#[test]
fn a_process_sharing_the_servers_state_mails_the_servers_sessions_as_this_machine() {
    let peers = private_dir();
    let cwd = peers.path().canonicalize().unwrap();
    let own = PeerHost::unlinked_in(cwd.clone(), Arc::default()).unwrap();
    let rig = Rig::around(TestServer::start_claimed_with_access(messaging(Some(
        own.clone(),
    ))));
    let process_peers = private_dir();
    let process_host =
        PeerHost::unlinked_in(process_peers.path().canonicalize().unwrap(), Arc::default())
            .unwrap();
    let store = LinkStore::open(rig.hub.state_dir.persistent_path()).unwrap();
    let id = store.identity().public().node_id().to_string();
    let _linked = LinkedProcess::tui(
        store,
        NodeParts {
            peer_host: Some(process_host.clone()),
            ..parts(&rig.hub.state_dir, &cwd, LinkService::ALL.into(), true)
        },
    )
    .unwrap();
    rig.until_online(&id, true);
    let on_server = register(&own, &cwd, None);
    let in_process = register(&process_host, &cwd, None);
    let to_server = listed(&in_process, on_server.session_id()).target;
    let to_process = listed(&on_server, in_process.session_id()).target;

    let sent = block_on(in_process.send(
        &to_server,
        TEXT,
        None,
        RequestIdentity::Call(REQUEST.into()),
    ))
    .unwrap();
    let answered = block_on(on_server.send(
        &to_process,
        TEXT,
        None,
        RequestIdentity::Call(REQUEST.into()),
    ))
    .unwrap();

    assert_eq!(
        [sent.status.as_str(), answered.status.as_str()],
        [STATUS_QUEUED; 2]
    );
    assert_eq!(claimed_machine(&on_server), None);
    assert_eq!(claimed_machine(&in_process), None);
}

#[test]
fn mail_to_an_unlinked_alias_waits_at_the_hub_until_it_links_again() {
    let rig = routing_mail(None);
    let sender = Machine::linked(&rig);
    let mut recipient = Machine::linked(&rig);
    let from = sender.register(None);
    let to = recipient.register(Some(ALIAS));
    eventually(NEVER_LISTED, || {
        listing(&from, to.session_id()).is_some_and(|peer| peer.handle.as_deref() == Some(ALIAS))
    });
    assert_eq!(pinned(&rig, ALIAS), recipient.id);
    recipient.unlink(&rig);
    eventually(STILL_LISTED, || listing(&from, to.session_id()).is_none());

    let receipt = block_on(from.send_named(
        &handle_address(ALIAS),
        TEXT,
        None,
        false,
        RequestIdentity::Call(REQUEST.into()),
    ))
    .unwrap();
    recipient.link(&rig);

    assert_eq!(
        (receipt.status.as_str(), receipt.reason.as_deref()),
        (STATUS_QUEUED, Some(QUEUED_AT_HUB))
    );
    eventually(NEVER_DELIVERED, || to.has_pending());
    assert!(to.held().is_empty());
}

/// Moves the mail queued for `alias` back by `age`, as though it had waited
/// at the hub that long.
fn age_queued_mail(rig: &Rig, alias: &str, age: Duration) {
    let mut store = SqliteMailStore::open(&rig.hub.state_dir).unwrap();
    let agent = store.pin(alias).unwrap().unwrap().agent;
    let age_ms = age.as_millis() as u64;
    for queued in store.queued(&agent).unwrap() {
        let mut delivery: Value = serde_json::from_str(&queued.mail.delivery).unwrap();
        let issued_ms = delivery[ISSUED_FIELD].as_u64().unwrap();
        delivery[ISSUED_FIELD] = (issued_ms - age_ms).into();
        store.delete(queued.id).unwrap();
        store
            .enqueue(&NewMail {
                delivery: delivery.to_string(),
                created_ms: queued.mail.created_ms - age_ms,
                expires_ms: queued.mail.expires_ms - age_ms,
                ..queued.mail
            })
            .unwrap();
    }
}

/// The mail waited at the hub longer than its sender could retry it, which
/// the recipient takes from the hub's queue all the same.
#[test]
fn mail_queued_for_an_alias_reaches_it_once_it_links_to_the_restarted_hub() {
    let rig = routing_mail(None);
    let sender = Machine::linked(&rig);
    let mut recipient = Machine::linked(&rig);
    let from = sender.register(None);
    let to = recipient.register(Some(ALIAS));
    assert_eq!(pinned(&rig, ALIAS), recipient.id);
    recipient.unlink(&rig);
    eventually(STILL_LISTED, || listing(&from, to.session_id()).is_none());
    let receipt = block_on(from.send_named(
        &handle_address(ALIAS),
        TEXT,
        None,
        false,
        RequestIdentity::Call(REQUEST.into()),
    ))
    .unwrap();
    assert_eq!(
        (receipt.status.as_str(), receipt.reason.as_deref()),
        (STATUS_QUEUED, Some(QUEUED_AT_HUB))
    );

    let rig = Rig {
        hub: rig.hub.restart_with_access(messaging(None)),
        token: rig.token,
    };
    age_queued_mail(&rig, ALIAS, QUEUED_FOR);
    recipient.follow(&rig);
    recipient.link(&rig);

    eventually(NEVER_DELIVERED, || to.has_pending());
    assert!(to.held().is_empty());
}

fn log_of(topic: &str) -> MailCommand {
    MailCommand::Log {
        channel: LogChannel::Topics {
            pattern: topic.to_owned(),
        },
        limit: 1,
    }
}

#[test]
fn a_command_from_outside_every_session_reaches_the_only_paired_hub() {
    let rig = routing_mail(None);
    let state = private_dir();
    pair_hub(
        &LinkStore::open(state.path()).unwrap(),
        &rig.invite(),
        Some(HUB_LABEL),
        true,
    )
    .unwrap();
    let send = |command| mail_command(&state_dir(&state), &LinkConfig::default(), command);

    let published = send(MailCommand::Publish {
        from: CONTROLLER.to_owned(),
        topic: TOPIC.to_owned(),
        text: TEXT.to_owned(),
        key: None,
        quiet: false,
    })
    .unwrap();
    let logged = send(log_of(TOPIC)).unwrap();

    assert!(
        matches!(published, CommandAnswer::Receipt { .. }),
        "{published:?}"
    );
    let CommandAnswer::Log { entries } = logged else {
        panic!("{NEVER_ANSWERED}: {logged:?}");
    };
    let texts: Vec<_> = entries
        .iter()
        .map(|entry| entry.message.message.text.as_str())
        .collect();
    assert_eq!(texts, [TEXT]);
}

/// The command a hub reads once a mail client sent it `command`, or why the
/// client sent none. The hub is of a build before spaces unless `offers`.
async fn read_by_hub(offers: bool, command: MailCommand) -> Result<MailCommand, String> {
    let (hub, _hub_state) = mail_hub(false);
    let paired = Paired::with(&hub).await;
    let mut greeting = link_hello(
        paired.hub_session.local_identity(),
        random_id().unwrap(),
        ProcessKind::Server,
    );
    if !offers {
        greeting.features.remove(MAIL_ACTOR_FEATURE);
    }
    let options = LinkOptions {
        addresses: Vec::new(),
        hello: greeting,
        link_epoch: Counter(FIRST_EPOCH),
        authorize: Arc::new(|_| Ok(())),
    };
    let (link, driver) = Link::start(paired.hub_session, options).unwrap();
    tokio::spawn(driver);
    let reading = tokio::spawn(async move {
        let (_, responder) = link.accept().await.ok()?;
        let mut channel = responder.accept().await.unwrap();
        read_frame(&mut channel).await.unwrap();
        let welcome = MailFrame::Welcome {
            node: HUB_LABEL.to_owned(),
            label: HUB_LABEL.to_owned(),
            control: false,
        };
        write_frame(&mut channel, &welcome).await.unwrap();
        let Some(MailFrame::Command { id, command }) = read_frame(&mut channel).await.unwrap()
        else {
            return None;
        };
        let answer = Box::new(CommandAnswer::Deleted);
        write_frame(&mut channel, &MailFrame::Answer { id, answer })
            .await
            .unwrap();
        Some(*command)
    });
    let store = LinkStore::open(paired.state.path()).unwrap();
    let options = mail_only_options(&store, random_id().unwrap(), FIRST_EPOCH);

    command_over(paired.node_session, options, HUB_LABEL.to_owned(), command)
        .await
        .map_err(|error| error.to_string())?;
    Ok(reading.await.unwrap().expect(NEVER_READ))
}

fn session_in(space: SpaceId) -> MailActor {
    MailActor::Session {
        session: SessionId::generate(),
        space,
    }
}

#[test_case(MailActor::Owner; "the_owner")]
#[test_case(session_in(GENERAL); "a_session_in_general")]
#[test_case(session_in(SpaceId::generate()); "a_session_of_another_space")]
#[tokio::test(flavor = "multi_thread")]
async fn a_paired_hub_reads_whose_command_it_runs_unless_it_is_too_old_to(actor: MailActor) {
    let elsewhere = matches!(actor, MailActor::Session { space, .. } if space != GENERAL);
    let bare = log_of(TOPIC);
    let command = MailCommand::As {
        actor,
        request: Box::new(bare.clone()),
    };

    let read = read_by_hub(true, command.clone()).await;
    let read_before_spaces = read_by_hub(false, command.clone()).await;

    assert_eq!(read, Ok(command));
    let expected = if elsewhere {
        Err(HUB_BEFORE_SPACES.to_owned())
    } else {
        Ok(bare)
    };
    assert_eq!(read_before_spaces, expected);
}

#[test]
fn a_command_goes_to_the_server_of_this_machine_while_it_runs() {
    let rig = Rig::around(TestServer::start_claimed_with_access(messaging(None)));

    let answer = mail_command(&rig.hub.state_dir, &LinkConfig::default(), log_of(TOPIC)).unwrap();

    assert_eq!(
        answer,
        CommandAnswer::Log {
            entries: Vec::new()
        }
    );
}

#[test]
fn a_machine_whose_hub_routes_no_mail_has_no_hub() {
    let rig = Rig::around(TestServer::start_with_access(Access {
        idle: true,
        ..Access::default()
    }));
    let machine = Machine::linked(&rig);
    let session = machine.register(None);

    assert_eq!(block_on(session.list()).unwrap_err(), NO_HUB);
}

/// `session` as `GET /api/messaging/participants` lists it, once `listed`
/// holds of it.
fn participant(
    rig: &Rig,
    session: &PeerSession,
    what: &str,
    listed: impl Fn(&Value) -> bool,
) -> Value {
    let wanted = Value::from(session.session_id().to_string());
    let mut found = None;
    eventually(what, || {
        let reply = rig.send(Method::GET, PARTICIPANTS_PATH, None);
        let page: Value = serde_json::from_str(&reply.body).unwrap();
        found = page[PARTICIPANTS_FIELD]
            .as_array()
            .into_iter()
            .flatten()
            .find(|participant| participant[SESSION_FIELD] == wanted && listed(participant))
            .cloned();
        found.is_some()
    });
    found.unwrap()
}

/// Subscribes the participant `read` lists to [`PATTERN`] through
/// `POST /api/messaging/membership`, at the revision it lists.
fn subscribe(rig: &Rig, read: &Value) -> (StatusCode, Value) {
    let reply = rig.send(
        Method::POST,
        MEMBERSHIP_PATH,
        Some(json!({
            INSTANCE_FIELD: read[INSTANCE_FIELD],
            REVISION_FIELD: read[REVISION_FIELD],
            ACTION_FIELD: SUBSCRIBE,
            VALUE_FIELD: PATTERN,
        })),
    );
    (reply.status, serde_json::from_str(&reply.body).unwrap())
}

/// The owner reads the sessions of every linked machine from the hub, and
/// changes the memberships of those on a machine it grants `mail:control`,
/// which pairing alone never grants.
#[test]
fn the_owner_changes_memberships_only_on_machines_granted_control() {
    let rig = routing_mail(None);
    let mut granted = Machine::paired(&rig, false);
    let withheld = Machine::linked(&rig);
    let every = Scope::ALL.map(Scope::name);
    let regranted = rig.send(
        Method::PATCH,
        &node_path(&granted.id),
        Some(json!({ SCOPES_FIELD: every })),
    );
    assert_eq!(regranted.status, StatusCode::OK, "{}", regranted.body);
    granted.link(&rig);
    let controlled = granted.register(None);
    let kept = withheld.register(None);
    let read = participant(&rig, &controlled, NEVER_PARTICIPATED, |_| true);
    let read_kept = participant(&rig, &kept, NEVER_PARTICIPATED, |_| true);

    let (changed, applied) = subscribe(&rig, &read);
    let (refused, why_refused) = subscribe(&rig, &read_kept);
    let (stale, why_stale) = subscribe(&rig, &read);

    assert_eq!(
        (&read[CONTROL_FIELD], &read_kept[CONTROL_FIELD]),
        (&json!(true), &json!(false))
    );
    assert_eq!(changed, StatusCode::OK, "{applied}");
    assert_eq!(
        (&applied[CHANGED_FIELD], &applied[SAVED_FIELD]),
        (&json!(true), &json!(EPHEMERAL))
    );
    assert_eq!(controlled.controls().topics, [PATTERN]);
    assert_eq!(refused, StatusCode::CONFLICT);
    assert_eq!(why_refused[DETAIL_FIELD], CONTROL_NOT_GRANTED);
    assert!(kept.controls().topics.is_empty());
    assert_eq!(stale, StatusCode::CONFLICT);
    assert_eq!(why_stale[DETAIL_FIELD], STALE_REVISION);
    let revised = participant(&rig, &controlled, NEVER_REVISED, |listed| {
        listed[TOPICS_FIELD] == json!([PATTERN])
    });
    assert_eq!(revised[REVISION_FIELD], applied[REVISION_FIELD]);
}
