//! R-CPEER: a remote tab follows its host's peer registration as the host's own tab does. It
//! shows what the registration holds, and the host does what the tab asks of it.

use std::fs::Permissions;
use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use caudra_agent::peers::{
    PeerDecisionResult, PeerDescriptor, PeerHost, PeerSession, RequestIdentity, handle_address,
    history_retention,
};
use caudra_agent::{AgentConfig, AgentMode};
use caudra_config::{Feature, FeatureFlags, InboundPolicy, MessagingConfig};
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, CacheKey, ContentBlock, Message, Model, ModelInfo, PeerAudience, ProviderEvent,
    RequestOptions, Role, StopReason, StreamResponse,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::messages::{GroupPolicy, MessageLog};
use caudra_storage::sessions::PermissionMode;
use crossterm::event::KeyCode;
use flume::{Receiver, Sender};
use smol::Timer;
use smol::future;
use tempfile::TempDir;

use super::{Hosted, attach, with_loop};
use crate::agent::FollowedPeer;
use crate::app::mode::{Mode, PlanState};
use crate::app::tests::rendered;
use crate::app::{App, Msg};
use crate::components::command::words::{
    APPROVE_ARG, INBOUND_ARG, JOIN_ARG, LEAVE_ARG, REFUSE_ARG, SUBSCRIBE_ARG,
};
use crate::components::{Action, DisplayRole, key};
use crate::event_loop::EventLoop;
use crate::event_loop::peers::{
    INBOUND_SET, LEFT, decision_notice, joined_notice, subscriptions_summary,
};
use crate::repaint::IDLE_POLL;

const PEER_DIRECTORY_MODE: u32 = 0o700;
/// Where [`PeerHost::start_in`] keeps the history its sessions share.
const HISTORY_DIRECTORY: &str = "history";
const SENDER: &str = "reviewer";
const HELD_TEXT: &str = "rerun the nightly migration";
const HELD_REQUEST: &str = "held-request";
const ANSWER: &str = "on it";
const TOPIC: &str = "deploys.*";
const GROUP: &str = "ci-triage";
const GROUP_PATTERN: &str = "ci.*";
const WORK_TOPIC: &str = "ci.failures";
const WORK_TEXT: &str = "the nightly build failed";
const WORK_REQUEST: &str = "nightly-failure";
/// Work published while the host's session holds what peers send, which it passes over.
const SKIPPED_REQUEST: &str = "weekly-failure";
/// How long a test waits for what the host and its link settle before it fails.
const SETTLE_WITHIN: Duration = Duration::from_secs(30);
const REMOTE: usize = 1;
const UNREGISTERED: &str = "the host's session registers with its tab's messaging";
const UNLISTED: &str = "the host's session is listed to its peers";
const UNSENT: &str = "a peer sends the host's session a message";
const UNPUBLISHED: &str = "a peer publishes work for the host's group";
const NAME_UNSHOWN: &str = "a remote tab must show its host's messaging name and held messages";
const APPROVAL_UNRUN: &str = "a remote tab must approve a held message, which its host then runs";
const INBOUND_UNCHANGED: &str = "a remote tab must change its host's inbound policy";
const SUBSCRIPTIONS_UNCHANGED: &str = "a remote tab must change its host's subscriptions";
const GROUPS_UNCHANGED: &str = "a remote tab must join and leave a group on its host";
const HOST_CHANGE_UNFOLLOWED: &str =
    "a remote tab must follow a change the host's own tab made to the registration";
const READS_DIVERGED: &str =
    "a remote tab must read its host's registration as the host's tab does";
/// How a read that answered something starts, and how one that answered an empty list ends.
const READ_SOME: &str = "Ok(";
const READ_NONE: &str = "[])";
/// The most messages a test pages through at once.
const PAGE: usize = 10;
const NOTICE_NOT_ONCE: &str =
    "each remote tab must show each work notice once, and the host's own tab still take it";

/// Answers every request at once, telling the test what it asked.
struct Answering(Sender<Vec<Message>>);

impl Provider for Answering {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        messages: &'a [Message],
        _: &'a str,
        _: &'a serde_json::Value,
        _: &'a Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        let _ = self.0.send(messages.to_vec());
        Box::pin(async {
            Ok(StreamResponse {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: ANSWER.into(),
                    }],
                    ..Default::default()
                },
                stop_reason: Some(StopReason::EndTurn),
                ..Default::default()
            })
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// A hosted session registered with messaging of its own, beside a peer that writes to it.
struct Messaging {
    hosted: Hosted,
    sender: PeerSession,
    asked: Receiver<Vec<Message>>,
    history: StateDir,
    _peers: Arc<PeerHost>,
    _directory: TempDir,
}

impl Messaging {
    fn start(inbound: InboundPolicy) -> Self {
        let directory = tempfile::Builder::new()
            .permissions(Permissions::from_mode(PEER_DIRECTORY_MODE))
            .tempdir()
            .unwrap();
        let cwd = directory.path().canonicalize().unwrap();
        let peers = Arc::new(PeerHost::start_in(cwd.clone(), Arc::default()).unwrap());
        let (asking, asked) = flume::unbounded();
        let config = AgentConfig {
            features: FeatureFlags::NONE.with(Feature::AgentMessaging),
            messaging: MessagingConfig {
                inbound,
                ..MessagingConfig::default()
            },
            generate_titles: false,
            summarize_memory: false,
            ..AgentConfig::default()
        };
        let hosted = Hosted::opened(
            Arc::new(Answering(asking)),
            |app, tab| {
                in_build_mode(app);
                tab.peers = Some(Arc::clone(&peers));
            },
            config,
        );
        let sender = peers
            .register(PeerDescriptor {
                session_id: SessionId::generate(),
                name: SENDER.into(),
                cwd: cwd.clone(),
                mode: AgentMode::Build,
                permission_mode: PermissionMode::Ask,
                inbound: InboundPolicy::Auto,
                blocked: false,
                busy: false,
            })
            .unwrap();
        Self {
            hosted,
            sender,
            asked,
            history: StateDir::from_path(cwd.join(HISTORY_DIRECTORY)),
            _peers: peers,
            _directory: directory,
        }
    }

    /// The registration the host's own tab follows.
    fn registration(&self) -> PeerSession {
        self.hosted.handles.peer().current().expect(UNREGISTERED)
    }

    /// Sends the host's session [`HELD_TEXT`].
    fn send(&self) {
        let session = self.registration().session_id();
        smol::block_on(async {
            let target = self
                .sender
                .list()
                .await
                .unwrap()
                .into_iter()
                .find(|peer| peer.session_id == session)
                .expect(UNLISTED)
                .target;
            self.sender
                .send(
                    &target,
                    HELD_TEXT,
                    None,
                    RequestIdentity::Call(HELD_REQUEST.into()),
                )
                .await
                .expect(UNSENT);
        });
    }

    /// Rejects the message the host's session holds, from the host's own tab.
    fn reject_held(&self) {
        let registration = self.registration();
        let held = registration.inbox_snapshot().unwrap().messages[0]
            .message_id
            .clone();
        registration.reject(&held).unwrap();
    }

    /// Creates [`GROUP`], which takes the work published on its topics.
    fn create_group(&self) {
        let messaging = MessagingConfig::default();
        let now = u64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_millis(),
        )
        .unwrap();
        MessageLog::open(&self.history, &history_retention(&messaging), now)
            .unwrap()
            .create_group(
                GROUP,
                &[GROUP_PATTERN.to_owned()],
                &GroupPolicy::default(),
                now,
            )
            .unwrap();
    }

    /// Publishes [`WORK_TEXT`] for [`GROUP`] as `request`.
    fn publish(&self, request: &str) {
        let topic = PeerAudience::Topic {
            topic: WORK_TOPIC.into(),
        };
        smol::block_on(self.sender.publish(
            topic,
            WORK_TEXT,
            RequestIdentity::Call(request.into()),
        ))
        .expect(UNPUBLISHED);
    }

    /// Whether the host's session asked its model about `text` since the last call.
    fn ran(&self, text: &str) -> bool {
        self.asked.try_iter().any(|messages| {
            messages.iter().any(|message| {
                message.content.iter().any(
                    |block| matches!(block, ContentBlock::Text { text: said } if said.contains(text)),
                )
            })
        })
    }

    fn stop(self) {
        self.hosted.stop();
    }
}

/// Has `app` show its session in build mode, as the host runs it, so that no switch changes
/// what a peer's message was approved under.
fn in_build_mode(app: &mut App) {
    app.state.mode = Mode::Build;
    app.state.applied_mode = Mode::Build;
    app.state.plan = PlanState::None;
}

/// Runs the loop's passes at the pace a running loop polls at, until `done` or the deadline,
/// and says whether `done` came.
fn drive_until(
    event_loop: &mut EventLoop<'_>,
    mut done: impl FnMut(&mut EventLoop<'_>) -> bool,
) -> bool {
    let deadline = Instant::now() + SETTLE_WITHIN;
    while !done(event_loop) {
        if Instant::now() >= deadline {
            return false;
        }
        if let Some(wake) = event_loop.next_wake(IDLE_POLL) {
            event_loop.handle_wake(wake).unwrap();
        }
        let _ = event_loop.drain_channels().unwrap();
    }
    true
}

fn command(event_loop: &mut EventLoop<'_>, action: Action) {
    event_loop.dispatch(REMOTE, vec![action]);
}

fn press(event_loop: &mut EventLoop<'_>, code: KeyCode) {
    let actions = event_loop.sessions[REMOTE].handle_native_input(Msg::Key(key(code)));
    event_loop.dispatch(REMOTE, actions);
}

fn notices(event_loop: &mut EventLoop<'_>, index: usize) -> Vec<String> {
    let chat = event_loop.sessions[index].app.main_chat();
    (0..chat.message_count())
        .filter_map(|message| chat.message_at(message))
        .filter(|message| message.role == DisplayRole::Notice)
        .map(|message| message.text.clone())
        .collect()
}

fn flashed(event_loop: &EventLoop<'_>) -> Option<String> {
    event_loop.sessions[REMOTE]
        .app
        .status_bar
        .flash_text()
        .map(str::to_owned)
}

/// Opens a remote tab on `messaging`'s session in `event_loop`, once it follows the host's
/// registration.
fn attached(event_loop: &mut EventLoop<'_>, messaging: &Messaging) {
    attach(event_loop, &messaging.hosted.address());
    let app = &mut event_loop.sessions[REMOTE].app;
    app.features = FeatureFlags::all();
    in_build_mode(app);
    let followed = drive_until(event_loop, |event_loop| {
        let handle = messaging
            .registration()
            .handle()
            .map(|handle| handle_address(&handle));
        handle.is_some() && event_loop.sessions[REMOTE].messaging_name() == handle
    });
    assert!(followed, "{NAME_UNSHOWN}");
}

#[test]
fn a_remote_tab_shows_its_hosts_messaging_name_and_held_messages() {
    let messaging = Messaging::start(InboundPolicy::Hold);

    with_loop(Some(messaging.hosted.attacher()), None, |event_loop| {
        attached(event_loop, &messaging);
        let unheld = event_loop.sessions[REMOTE].holds_peer_messages();
        messaging.send();
        let held = drive_until(event_loop, |event_loop| {
            event_loop.sessions[REMOTE].holds_peer_messages()
        });

        assert_eq!((unheld, held), (false, true), "{NAME_UNSHOWN}");
        assert_eq!(messaging.registration().held_count(), 1, "{NAME_UNSHOWN}");
    });
    messaging.stop();
}

#[test]
fn a_remote_tab_approves_a_held_message_its_host_then_runs() {
    let messaging = Messaging::start(InboundPolicy::Hold);

    with_loop(Some(messaging.hosted.attacher()), None, |event_loop| {
        attached(event_loop, &messaging);
        messaging.send();
        let id = messaging.registration().inbox_snapshot().unwrap().messages[0]
            .message_id
            .clone();
        command(event_loop, Action::PeerMessages(String::new()));
        let reviewed = drive_until(event_loop, |event_loop| {
            rendered(&mut event_loop.sessions[REMOTE].app);
            let shown = event_loop.sessions[REMOTE]
                .app
                .peer_manager
                .reviewed_message()
                .is_some();
            if !shown {
                press(event_loop, KeyCode::Enter);
            }
            shown
        });
        event_loop.sessions[REMOTE].capture_peer_review();
        event_loop.sessions[REMOTE].app.peer_manager.close();
        command(
            event_loop,
            Action::PeerMessages(format!("{APPROVE_ARG} {id}")),
        );
        let decided = drive_until(event_loop, |event_loop| {
            flashed(event_loop).as_deref() == Some(decision_notice(&PeerDecisionResult::Queued))
        });
        let ran = drive_until(event_loop, |_| messaging.ran(HELD_TEXT));
        assert!(reviewed && ran && decided, "{APPROVAL_UNRUN}");
        assert_eq!(messaging.registration().held_count(), 0, "{APPROVAL_UNRUN}");
    });
    messaging.stop();
}

#[test]
fn a_remote_tab_changes_its_hosts_inbound_policy_and_subscriptions() {
    let messaging = Messaging::start(InboundPolicy::Hold);
    let subscribed = subscriptions_summary(&[TOPIC.to_owned()], false);

    with_loop(Some(messaging.hosted.attacher()), None, |event_loop| {
        attached(event_loop, &messaging);
        command(
            event_loop,
            Action::PeerMessages(format!("{INBOUND_ARG} {REFUSE_ARG}")),
        );
        let refused = drive_until(event_loop, |event_loop| {
            flashed(event_loop) == Some(format!("{INBOUND_SET} {:?}", InboundPolicy::Refuse))
        });
        command(
            event_loop,
            Action::PeerTopics(format!("{SUBSCRIBE_ARG} {TOPIC}")),
        );
        let shown = drive_until(event_loop, |event_loop| {
            notices(event_loop, REMOTE).contains(&subscribed)
        });

        assert!(refused, "{INBOUND_UNCHANGED}");
        assert_eq!(
            messaging.registration().descriptor().inbound,
            InboundPolicy::Refuse,
            "{INBOUND_UNCHANGED}"
        );
        assert!(shown, "{SUBSCRIPTIONS_UNCHANGED}");
        assert_eq!(
            messaging.registration().controls().topics,
            [TOPIC],
            "{SUBSCRIPTIONS_UNCHANGED}"
        );
    });
    messaging.stop();
}

/// A change the host's own tab makes to the registration moves nothing else on the link, and a
/// remote tab still follows it.
#[test]
fn a_remote_tab_follows_its_hosts_own_tab_changing_the_registration() {
    let messaging = Messaging::start(InboundPolicy::Hold);

    with_loop(Some(messaging.hosted.attacher()), None, |event_loop| {
        attached(event_loop, &messaging);
        messaging
            .registration()
            .set_inbound(InboundPolicy::Refuse)
            .unwrap();
        let followed = drive_until(event_loop, |event_loop| {
            event_loop.sessions[REMOTE]
                .handles
                .followed_peer()
                .is_some_and(|peer| peer.descriptor().inbound == InboundPolicy::Refuse)
        });

        assert!(followed, "{HOST_CHANGE_UNFOLLOWED}");
    });
    messaging.stop();
}

#[test]
fn a_remote_tab_joins_and_leaves_a_group_on_its_host() {
    let messaging = Messaging::start(InboundPolicy::Hold);
    messaging.create_group();
    let joined = joined_notice(GROUP, &InboundPolicy::Hold);
    let left = format!("{LEFT}{GROUP}");

    with_loop(Some(messaging.hosted.attacher()), None, |event_loop| {
        attached(event_loop, &messaging);
        command(
            event_loop,
            Action::PeerGroups(format!("{JOIN_ARG} {GROUP}")),
        );
        let shown_joined = drive_until(event_loop, |event_loop| {
            notices(event_loop, REMOTE).contains(&joined)
        });
        let membership = messaging.registration().controls().groups;
        command(
            event_loop,
            Action::PeerGroups(format!("{LEAVE_ARG} {GROUP}")),
        );
        let shown_left = drive_until(event_loop, |event_loop| {
            notices(event_loop, REMOTE).contains(&left)
        });

        assert!(shown_joined && shown_left, "{GROUPS_UNCHANGED}");
        assert_eq!(membership, [GROUP], "{GROUPS_UNCHANGED}");
        assert!(
            messaging.registration().controls().groups.is_empty(),
            "{GROUPS_UNCHANGED}"
        );
    });
    messaging.stop();
}

/// How many of `notices` the host's own tab took, once each.
fn taken_once(notices: &[String], taken: &[String]) -> usize {
    notices
        .iter()
        .filter(|notice| taken.contains(notice))
        .count()
}

/// Has `messaging`'s session take group work and end its turn without reporting it, which
/// pauses the work with a notice, then holds a message so a later frame follows the notice.
/// Answers the notices the host's own tab took.
fn work_noticed(messaging: &Messaging) -> Vec<String> {
    let registration = messaging.registration();
    smol::block_on(registration.join_group(GROUP)).unwrap();
    messaging.publish(WORK_REQUEST);
    let deadline = Instant::now() + SETTLE_WITHIN;
    let taken = loop {
        let changed = registration.notified();
        let taken: Vec<String> = registration
            .take_work_notices()
            .into_iter()
            .map(|notice| notice.text)
            .collect();
        let waited = async {
            changed.await;
            true
        };
        let lapsed = async {
            Timer::at(deadline).await;
            false
        };
        if !taken.is_empty() || !smol::block_on(future::or(waited, lapsed)) {
            break taken;
        }
    };
    registration.set_inbound(InboundPolicy::Hold).unwrap();
    messaging.send();
    taken
}

/// Whether `event_loop`'s remote tab showed every notice in `taken` and holds the message sent
/// after them.
fn followed_past(event_loop: &mut EventLoop<'_>, taken: &[String]) -> bool {
    drive_until(event_loop, |event_loop| {
        event_loop.sessions[REMOTE].holds_peer_messages()
            && taken_once(&notices(event_loop, REMOTE), taken) >= taken.len()
    })
}

/// Whether `event_loop`'s remote tab, past its notices, follows the host releasing the message
/// it held, so the tab ran its passes again after it showed them.
fn released(event_loop: &mut EventLoop<'_>) -> bool {
    drive_until(event_loop, |event_loop| {
        !event_loop.sessions[REMOTE].holds_peer_messages()
    })
}

#[test]
fn a_remote_tab_shows_each_work_notice_once_as_the_hosts_tab_does() {
    let messaging = Messaging::start(InboundPolicy::Accept);
    messaging.create_group();

    with_loop(Some(messaging.hosted.attacher()), None, |event_loop| {
        attached(event_loop, &messaging);
        let taken = work_noticed(&messaging);
        let followed = followed_past(event_loop, &taken);
        messaging.reject_held();
        let released = released(event_loop);

        assert!(
            !taken.is_empty() && followed && released,
            "{NOTICE_NOT_ONCE}"
        );
        assert_eq!(
            taken_once(&notices(event_loop, REMOTE), &taken),
            taken.len(),
            "{NOTICE_NOT_ONCE}"
        );
    });
    messaging.stop();
}

/// R-CPEER: two remote tabs on one host each show a work notice once, and the host's own tab
/// still takes it.
#[test]
fn two_remote_tabs_each_show_a_work_notice_once_beside_the_hosts_tab() {
    let messaging = Messaging::start(InboundPolicy::Accept);
    messaging.create_group();

    with_loop(Some(messaging.hosted.attacher()), None, |first| {
        attached(first, &messaging);
        with_loop(Some(messaging.hosted.attacher()), None, |second| {
            attached(second, &messaging);
            let taken = work_noticed(&messaging);
            let followed = [followed_past(first, &taken), followed_past(second, &taken)];
            messaging.reject_held();
            let released = [released(first), released(second)];

            assert!(!taken.is_empty(), "{NOTICE_NOT_ONCE}");
            assert_eq!(followed, [true, true], "{NOTICE_NOT_ONCE}");
            assert_eq!(released, [true, true], "{NOTICE_NOT_ONCE}");
            let shown = [
                taken_once(&notices(first, REMOTE), &taken),
                taken_once(&notices(second, REMOTE), &taken),
            ];
            assert_eq!(shown, [taken.len(), taken.len()], "{NOTICE_NOT_ONCE}");
        });
    });
    messaging.stop();
}

/// What `peer` answers each read of its group work and of the live directory, as text.
fn work_read(peer: &FollowedPeer) -> [String; 5] {
    smol::block_on(async {
        [
            format!("{:?}", peer.consumer_groups().await),
            format!("{:?}", peer.owned_work().await),
            format!("{:?}", peer.skipped_work().await),
            format!("{:?}", peer.list_named().await),
            format!("{:?}", peer.list().await),
        ]
    })
}

/// What `peer` answers each read of its message history, as text, with whether it holds a
/// channel to page through.
fn history_read(peer: &FollowedPeer) -> ([String; 3], bool) {
    smol::block_on(async {
        let channels = peer.message_channels().await;
        let first = channels
            .as_ref()
            .ok()
            .and_then(|channels| channels.first())
            .map(|summary| summary.channel.clone());
        let page = match first.clone() {
            Some(channel) => format!(
                "{:?}",
                peer.channel_messages(channel, None, None, PAGE).await
            ),
            None => String::new(),
        };
        (
            [
                format!("{:?}", peer.history_version().await),
                format!("{channels:?}"),
                page,
            ],
            first.is_some(),
        )
    })
}

/// A remote tab reads its host's group work, live directory, and message history as the host's
/// own tab reads them.
#[test]
fn a_remote_tab_reads_its_hosts_registration_as_the_hosts_tab_does() {
    let messaging = Messaging::start(InboundPolicy::Accept);
    messaging.create_group();

    with_loop(Some(messaging.hosted.attacher()), None, |event_loop| {
        attached(event_loop, &messaging);
        let taken = work_noticed(&messaging);
        messaging.publish(SKIPPED_REQUEST);
        let live = FollowedPeer::Live(messaging.registration());
        let mut copied = None;
        let work_alike = drive_until(event_loop, |event_loop| {
            copied = event_loop.sessions[REMOTE].handles.followed_peer();
            copied
                .as_ref()
                .is_some_and(|copied| work_read(copied) == work_read(&live))
        });
        let work = work_read(&live);
        let history_alike = drive_until(event_loop, |_| {
            copied.as_ref().is_some_and(|copied| {
                let read = history_read(copied);
                read.1 && read == history_read(&live)
            })
        });

        assert!(!taken.is_empty() && work_alike, "{READS_DIVERGED}");
        assert!(history_alike, "{READS_DIVERGED}");
        assert!(
            work.iter()
                .all(|read| read.starts_with(READ_SOME) && !read.ends_with(READ_NONE)),
            "{READS_DIVERGED}: {work:?}"
        );
    });
    messaging.stop();
}
