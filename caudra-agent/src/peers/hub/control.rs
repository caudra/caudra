//! The hub owner's changes to the memberships of live sessions: their topic
//! subscriptions, consumer groups and broadcast opt-in. The hub lists every
//! linked session as a [`Participant`] and asks the instance holding one to
//! apply a [`ControlOp`], only while it grants the instance's node
//! `mail:control`. The instance refuses unless the hub's welcome granted it,
//! applies the change through the session's own controls while they are
//! still at the revision the owner read, and saves them through the
//! session's own persistence. Nothing else, its inbound policy included,
//! changes.

use std::collections::BTreeMap;
use std::mem;
use std::slice;
use std::sync::{Arc, Weak};
use std::time::Duration;

use async_io::Timer;
use caudra_config::InboundPolicy;
use caudra_storage::id::{AgentId, SessionId};
use futures_lite::future;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

use super::super::topics::{add_patterns, parse_pattern, remove_patterns};
use super::super::work::{NOT_MEMBER, parse_group};
use super::super::{PeerHost, PeerInfo, PeerSession, Route, SessionState, lock};
use super::{Endpoint, MailFrame, MailFuture, MailRouter, MailStore, hex_encode, instance_id};

/// A memberships revision: this prefix, then the start of their digest.
const REVISION_PREFIX: &str = "rev_";
const REVISION_BYTES: usize = 8;
const SUBSCRIBE: &str = "subscribe";
const UNSUBSCRIBE: &str = "unsubscribe";
const JOIN: &str = "join";
const LEAVE: &str = "leave";
const BROADCASTS: &str = "broadcasts";
const ENABLED: &str = "true";
const DISABLED: &str = "false";
/// How long a change waits for the session's save before it answers that
/// the session's next save writes it, well within the hub's wait for the
/// answer.
const SAVE_WAIT: Duration = Duration::from_secs(5);
pub const UNKNOWN_INSTANCE: &str =
    "No live session runs as that instance; it ended, restarted or registered again";
pub const STALE_REVISION: &str =
    "The session's memberships changed since they were read; read them again";
pub const CONTROL_NOT_GRANTED: &str =
    "This hub does not grant the session's node the mail:control scope";
pub const CONTROL_UNREACHABLE: &str = "The machine holding the session is not reading its mail";
pub const CONTROL_UNANSWERED: &str = "The session's machine did not answer in time; it may have applied the change, so read it again before retrying";
pub const INVALID_MEMBERSHIP: &str = "A membership change is subscribe or unsubscribe with a topic pattern, join or leave with a consumer group, or broadcasts with true or false";

/// Whether the hub grants the owner control of an instance's memberships,
/// asked each time it would use it.
pub type ControlGate = Arc<dyn Fn() -> bool + Send + Sync>;
/// Saves a session's memberships as they are now, through its own
/// persistence.
pub type ControlSaver = Arc<dyn Fn() -> ControlSaving + Send + Sync>;
pub type ControlSaving = MailFuture<'static, Result<ControlSave, String>>;

/// One membership change, as the mail channel carries it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlOp {
    Subscribe { pattern: String },
    Unsubscribe { pattern: String },
    Join { group: String },
    Leave { group: String },
    Broadcasts { enabled: bool },
}

/// Whether the session's record holds a change it applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlSave {
    /// The session saved it.
    Saved,
    /// The session's next save writes it.
    Pending,
    /// The session keeps no record: the change lasts while it runs.
    Ephemeral,
    /// The session runs with it, but its save failed.
    Failed,
}

/// What an instance made of a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlApplied {
    /// The memberships' revision after the change.
    pub revision: String,
    /// False when the session already was as the change asked.
    pub changed: bool,
    pub saved: ControlSave,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_error: Option<String>,
}

/// A live session as the hub's owner sees it, wherever it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Participant {
    /// Names this registration of the session alone, never a later one.
    pub instance: String,
    pub node: String,
    pub machine: String,
    pub session: SessionId,
    pub name: String,
    pub handle: Option<String>,
    pub agent: Option<AgentId>,
    pub inbound: InboundPolicy,
    pub topics: Vec<String>,
    pub groups: Vec<String>,
    pub broadcasts: bool,
    /// Whether the hub lets its owner change the memberships.
    pub control: bool,
    pub revision: String,
}

/// The owner's change to one participant's memberships, read at `revision`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MembershipChange {
    pub instance: String,
    pub revision: String,
    pub action: String,
    #[serde(default)]
    pub value: String,
}

/// What a participant made of a [`MembershipChange`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MembershipResult {
    pub instance: String,
    #[serde(flatten)]
    pub applied: ControlApplied,
}

impl MembershipChange {
    /// The change, refused before it reaches any session when malformed.
    fn op(&self) -> Result<ControlOp, String> {
        let value = self.value.clone();
        match self.action.as_str() {
            SUBSCRIBE => parse_pattern(&value).map(|pattern| ControlOp::Subscribe { pattern }),
            UNSUBSCRIBE => Ok(ControlOp::Unsubscribe { pattern: value }),
            JOIN => parse_group(&value).map(|group| ControlOp::Join { group }),
            LEAVE => Ok(ControlOp::Leave { group: value }),
            BROADCASTS => match value.as_str() {
                ENABLED => Ok(ControlOp::Broadcasts { enabled: true }),
                DISABLED => Ok(ControlOp::Broadcasts { enabled: false }),
                _ => Err(INVALID_MEMBERSHIP.into()),
            },
            _ => Err(INVALID_MEMBERSHIP.into()),
        }
    }
}

/// The opaque revision of a session's memberships, which every change
/// compares before it applies.
fn revision(topics: &[String], broadcasts: bool, groups: &[String]) -> String {
    let mut digest = Sha256::new();
    for list in [topics, groups] {
        digest.update((list.len() as u64).to_be_bytes());
        for item in list {
            digest.update((item.len() as u64).to_be_bytes());
            digest.update(item.as_bytes());
        }
    }
    digest.update([u8::from(broadcasts)]);
    format!(
        "{REVISION_PREFIX}{}",
        hex_encode(&digest.finalize()[..REVISION_BYTES])
    )
}

fn participant(endpoint: &Endpoint, peer: &PeerInfo, holds_handle: bool) -> Option<Participant> {
    let route = Route::parse(&peer.target).ok()?;
    Some(Participant {
        instance: instance_id(&route),
        node: endpoint.node.id.clone(),
        machine: endpoint.node.label.clone(),
        session: peer.session_id,
        name: peer.name.clone(),
        handle: peer.handle.clone().filter(|_| holds_handle),
        agent: peer.agent,
        inbound: peer.inbound.clone(),
        topics: peer.topics.clone(),
        groups: peer.groups.clone(),
        broadcasts: peer.broadcasts,
        control: false,
        revision: revision(&peer.topics, peer.broadcasts, &peer.groups),
    })
}

/// Whether `gate` grants control now. A channel without one never does.
fn granted(gate: Option<&ControlGate>) -> bool {
    gate.is_some_and(|granted| granted())
}

impl<S: MailStore> MailRouter<S> {
    /// Every session each linked instance lists, its handle shown only for
    /// the session holding it. Grants are read outside the router's lock.
    pub fn participants(&self) -> Vec<Participant> {
        self.refresh_detached();
        let (listed, gates) = {
            let state = lock(&self.0.state);
            let mut listed = Vec::new();
            let mut gates = BTreeMap::new();
            for (&id, endpoint) in &state.endpoints {
                if endpoint.host.is_none() {
                    continue;
                }
                gates.insert(id, endpoint.control.clone());
                listed.extend(endpoint.roster.iter().filter_map(|peer| {
                    participant(endpoint, peer, state.owns(id, peer)).map(|shown| (id, shown))
                }));
            }
            (listed, gates)
        };
        let granted: BTreeMap<u64, bool> = gates
            .into_iter()
            .map(|(id, gate)| (id, granted(gate.as_ref())))
            .collect();
        listed
            .into_iter()
            .map(|(id, participant)| Participant {
                control: granted[&id],
                ..participant
            })
            .collect()
    }

    /// Asks the instance holding `change.instance` to apply the change, once
    /// the hub grants its node control, and answers what it made of it. A
    /// change that went out but was never answered may have applied.
    pub async fn change_membership(
        &self,
        change: MembershipChange,
    ) -> Result<MembershipResult, String> {
        let op = change.op()?;
        self.refresh_detached();
        let (endpoint, gate, route) = lock(&self.0.state)
            .endpoints
            .iter()
            .filter(|(_, endpoint)| endpoint.host.is_some())
            .find_map(|(&id, endpoint)| {
                endpoint
                    .roster
                    .iter()
                    .find(|peer| {
                        Route::parse(&peer.target)
                            .is_ok_and(|route| instance_id(&route) == change.instance)
                    })
                    .map(|peer| (id, endpoint.control.clone(), peer.target.clone()))
            })
            .ok_or(UNKNOWN_INSTANCE)?;
        if !granted(gate.as_ref()) {
            return Err(CONTROL_NOT_GRANTED.into());
        }
        let (id, answer) = {
            let mut state = lock(&self.0.state);
            let linked = state.endpoints.get_mut(&endpoint).ok_or(UNKNOWN_INSTANCE)?;
            let id = linked.next_forward;
            linked.next_forward += 1;
            linked
                .outbound
                .try_send(MailFrame::Control {
                    id,
                    route,
                    revision: change.revision,
                    op,
                })
                .map_err(|_| CONTROL_UNREACHABLE)?;
            let (answer, answered) = flume::bounded(1);
            linked.asks.insert(id, answer);
            (id, answered)
        };
        let answered = self
            .0
            .within(async { answer.recv_async().await.ok() })
            .await;
        if let Some(linked) = lock(&self.0.state).endpoints.get_mut(&endpoint) {
            linked.asks.remove(&id);
        }
        let Some(MailFrame::Controlled { result, .. }) = answered else {
            return Err(CONTROL_UNANSWERED.into());
        };
        Ok(MembershipResult {
            instance: change.instance,
            applied: result?,
        })
    }
}

impl PeerHost {
    /// Applies the owner's `op` to the live registration `route` names, while
    /// its memberships are still at `revision`, then saves them through the
    /// session's own persistence.
    pub(crate) async fn control(
        &self,
        route: &str,
        revision: &str,
        op: ControlOp,
    ) -> Result<ControlApplied, String> {
        let session = self.controlled(route)?;
        let changed = session.apply_control(revision, op).await?;
        let (after, saver) = {
            let state = lock(&session.0.state);
            (memberships(&state), state.control_saver.clone())
        };
        let (saved, save_error) = match saver {
            None => (ControlSave::Ephemeral, None),
            Some(save) => match future::or(save(), async {
                Timer::after(SAVE_WAIT).await;
                Ok(ControlSave::Pending)
            })
            .await
            {
                Ok(saved) => (saved, None),
                Err(error) => {
                    warn!(%error, session = %session.session_id(), "memberships the hub's owner changed were not saved");
                    (ControlSave::Failed, Some(error))
                }
            },
        };
        Ok(ControlApplied {
            revision: after,
            changed,
            saved,
            save_error,
        })
    }

    /// The open registration `route` names: its host, session and
    /// generation alike.
    fn controlled(&self, route: &str) -> Result<PeerSession, String> {
        let route = Route::parse(route).map_err(|_| UNKNOWN_INSTANCE.to_owned())?;
        lock(&self.0.sessions)
            .get(&route.session)
            .and_then(Weak::upgrade)
            .filter(|session| session.route == route && lock(&session.state).open)
            .map(PeerSession)
            .ok_or_else(|| UNKNOWN_INSTANCE.into())
    }
}

/// The revision of `state`'s memberships.
fn memberships(state: &SessionState) -> String {
    revision(&state.topics, state.broadcasts, &state.groups)
}

/// Sets `slot` to `value`, answering whether that changed it.
fn set<T: PartialEq>(slot: &mut T, value: T) -> bool {
    mem::replace(slot, value) != *slot
}

/// What a change does next once its revision matched.
enum Step {
    Applied(bool),
    /// Joins a group the session is not in, which the hub must confirm.
    Join(String),
}

impl PeerSession {
    /// Saves the memberships the hub's owner changes through `saver`.
    pub(crate) fn set_control_saver(&self, saver: ControlSaver) {
        lock(&self.0.state).control_saver = Some(saver);
    }

    /// Applies `op` as the session's own controls do, under the same lock
    /// that checks `revision`, so no edit made since the owner read the
    /// memberships is overwritten. A join confirms its group with the hub
    /// first, as a join in the session does. A new subscription catches up
    /// as one in the session does.
    async fn apply_control(&self, revision: &str, op: ControlOp) -> Result<bool, String> {
        let catches_up = matches!(op, ControlOp::Subscribe { .. });
        let step = {
            let mut state = lock(&self.0.state);
            state.ensure_open()?;
            if memberships(&state) != revision {
                return Err(STALE_REVISION.into());
            }
            match op {
                ControlOp::Subscribe { pattern } => {
                    let topics = add_patterns(&state.topics, slice::from_ref(&pattern))?;
                    Step::Applied(set(&mut state.topics, topics))
                }
                ControlOp::Unsubscribe { pattern } => {
                    let topics = remove_patterns(&state.topics, slice::from_ref(&pattern))?;
                    Step::Applied(set(&mut state.topics, topics))
                }
                ControlOp::Broadcasts { enabled } => {
                    Step::Applied(set(&mut state.broadcasts, enabled))
                }
                ControlOp::Leave { group } => {
                    if !state.groups.contains(&group) {
                        return Err(NOT_MEMBER.into());
                    }
                    state.groups.retain(|held| *held != group);
                    state.reevaluate_work();
                    Step::Applied(true)
                }
                ControlOp::Join { group } => {
                    let group = parse_group(&group)?;
                    if state.groups.contains(&group) {
                        Step::Applied(false)
                    } else {
                        Step::Join(group)
                    }
                }
            }
        };
        let changed = match step {
            Step::Applied(changed) => {
                if changed {
                    self.0.host.changed.notify(usize::MAX);
                }
                changed
            }
            Step::Join(group) => {
                self.join_group(&group).await?;
                true
            }
        };
        if changed
            && catches_up
            && let Err(error) = self.catch_up().await
        {
            warn!(%error, session = %self.session_id(), "a new subscription did not catch up");
        }
        Ok(changed)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use caudra_config::InboundPolicy;
    use caudra_storage::id::SessionId;
    use caudra_storage::messages::GroupPolicy;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        CONTROL_NOT_GRANTED, CONTROL_UNANSWERED, ControlApplied, ControlGate, ControlOp,
        ControlSave, INVALID_MEMBERSHIP, MembershipChange, Participant, STALE_REVISION,
        UNKNOWN_INSTANCE, lock, memberships,
    };
    use crate::peers::hub::{MailConnection, MailRouter, MemoryMailStore, instance_id, loopback};
    use crate::peers::mail::{MailClient, MailFrame, SenderNode};
    use crate::peers::tests::{descriptor, directory};
    use crate::peers::topics::MISSING_PATTERN;
    use crate::peers::work::NOT_MEMBER;
    use crate::peers::{PeerHost, PeerInfo, PeerSession, Route, token, wall_ms};

    const PATTERN: &str = "ci.*";
    const OTHER_PATTERN: &str = "deploy.*";
    const GROUP: &str = "ci-triage";
    const REMOTE_NODE: &str = "laptop";
    const SAVE_FAILED: &str = "database or disk is full";
    const ENABLED: &str = "true";

    fn change(participant: &Participant, action: &str, value: &str) -> MembershipChange {
        MembershipChange {
            instance: participant.instance.clone(),
            revision: participant.revision.clone(),
            action: action.into(),
            value: value.into(),
        }
    }

    fn only(router: &MailRouter<MemoryMailStore>, session: &PeerSession) -> Participant {
        router
            .participants()
            .into_iter()
            .find(|participant| participant.session == session.session_id())
            .unwrap()
    }

    /// A session on the hub's own machine, whose memberships the owner
    /// controls.
    fn own() -> (TempDir, PeerHost, PeerSession, MailRouter<MemoryMailStore>) {
        let directory = directory();
        let host =
            PeerHost::start_in(directory.path().to_owned(), Arc::new(AtomicUsize::new(0))).unwrap();
        let session = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        let router = loopback(directory.path()).unwrap();
        (directory, host, session, router)
    }

    async fn create_group(session: &PeerSession, name: &str) {
        let name = name.to_owned();
        session
            .0
            .host
            .hub_history()
            .query(move |log| {
                log.create_group(
                    &name,
                    &[PATTERN.to_owned()],
                    &GroupPolicy::default(),
                    wall_ms(),
                )
                .map(drop)
            })
            .await
            .unwrap();
    }

    #[test]
    fn the_owner_subscribes_a_session_on_its_own_machine() {
        let (_directory, _host, session, router) = own();
        let before = only(&router, &session);
        assert!(before.control);

        let result =
            future::block_on(router.change_membership(change(&before, "subscribe", PATTERN)))
                .unwrap();

        let after = only(&router, &session);
        assert_eq!(session.controls().topics, [PATTERN]);
        assert_eq!(after.topics, [PATTERN]);
        assert_eq!(
            result.applied,
            ControlApplied {
                revision: after.revision.clone(),
                changed: true,
                saved: ControlSave::Ephemeral,
                save_error: None,
            }
        );
        assert_eq!(result.instance, before.instance);
        assert_ne!(after.revision, before.revision);
    }

    /// A change the owner read before the session's own edit never
    /// overwrites it.
    #[test]
    fn a_change_read_before_the_sessions_own_edit_is_stale() {
        let (_directory, _host, session, router) = own();
        let read = only(&router, &session);
        session
            .set_subscriptions(vec![OTHER_PATTERN.into()], false)
            .unwrap();

        let refused =
            future::block_on(router.change_membership(change(&read, "subscribe", PATTERN)));

        assert_eq!(refused.unwrap_err(), STALE_REVISION);
        assert_eq!(session.controls().topics, [OTHER_PATTERN]);
    }

    #[test]
    fn a_retry_after_the_change_applied_is_stale() {
        let (_directory, _host, session, router) = own();
        let read = only(&router, &session);
        let enable = change(&read, "broadcasts", ENABLED);
        future::block_on(router.change_membership(enable.clone())).unwrap();

        let retried = future::block_on(router.change_membership(enable));

        assert_eq!(retried.unwrap_err(), STALE_REVISION);
        assert!(session.controls().broadcasts);
    }

    /// A new registration of the same session is another instance, which a
    /// change read from the last one never reaches.
    #[test]
    fn a_session_registered_again_is_another_instance() {
        let (_directory, host, session, router) = own();
        let read = only(&router, &session);
        let registered = session.descriptor();
        session.close();
        let again = host.register(registered).unwrap();

        let refused =
            future::block_on(router.change_membership(change(&read, "subscribe", PATTERN)));

        assert_eq!(refused.unwrap_err(), UNKNOWN_INSTANCE);
        assert_ne!(only(&router, &again).instance, read.instance);
        assert!(again.controls().topics.is_empty());
    }

    #[test_case("rename", PATTERN ; "unknown_action")]
    #[test_case("broadcasts", "maybe" ; "broadcasts_without_a_switch")]
    fn a_malformed_change_reaches_no_session(action: &str, value: &str) {
        let (_directory, _host, session, router) = own();
        let read = only(&router, &session);

        let refused = future::block_on(router.change_membership(change(&read, action, value)));

        assert_eq!(refused.unwrap_err(), INVALID_MEMBERSHIP);
    }

    #[test_case("unsubscribe", PATTERN, MISSING_PATTERN ; "unsubscribe_from_a_pattern_it_lacks")]
    #[test_case("leave", GROUP, NOT_MEMBER ; "leave_a_group_it_is_not_in")]
    fn a_change_the_session_refuses_names_why(action: &str, value: &str, why: &str) {
        let (_directory, _host, session, router) = own();
        let read = only(&router, &session);

        let refused = future::block_on(router.change_membership(change(&read, action, value)));

        assert!(refused.unwrap_err().starts_with(why));
    }

    #[test]
    fn the_owner_moves_a_session_into_and_out_of_a_group() {
        let (_directory, _host, session, router) = own();
        future::block_on(create_group(&session, GROUP));

        let joined = future::block_on(router.change_membership(change(
            &only(&router, &session),
            "join",
            GROUP,
        )))
        .unwrap();
        assert!(joined.applied.changed);
        assert_eq!(session.groups(), [GROUP]);

        let left = future::block_on(router.change_membership(change(
            &only(&router, &session),
            "leave",
            GROUP,
        )))
        .unwrap();
        assert!(left.applied.changed);
        assert!(session.groups().is_empty());
    }

    #[test_case(Ok(ControlSave::Saved), ControlSave::Saved, None ; "saved")]
    #[test_case(Err(SAVE_FAILED.to_owned()), ControlSave::Failed, Some(SAVE_FAILED) ; "failed")]
    fn a_change_says_whether_the_session_saved_it(
        saving: Result<ControlSave, String>,
        saved: ControlSave,
        save_error: Option<&str>,
    ) {
        let (_directory, _host, session, router) = own();
        session.set_control_saver(Arc::new(move || Box::pin(future::ready(saving.clone()))));
        let read = only(&router, &session);

        let result =
            future::block_on(router.change_membership(change(&read, "subscribe", PATTERN)))
                .unwrap();

        assert_eq!(
            (result.applied.saved, result.applied.save_error.as_deref()),
            (saved, save_error)
        );
        assert_eq!(session.controls().topics, [PATTERN]);
    }

    /// A node linked straight to `router`, listing one session, whose
    /// memberships the hub's owner controls while `gate` says so.
    fn linked(
        router: &MailRouter<MemoryMailStore>,
        gate: Option<ControlGate>,
    ) -> (
        MailConnection<MemoryMailStore>,
        flume::Receiver<MailFrame>,
        Route,
    ) {
        let node = SenderNode {
            id: REMOTE_NODE.into(),
            label: REMOTE_NODE.into(),
        };
        let (connection, frames) = match gate {
            Some(gate) => router.connect_controlled(node, gate),
            None => router.connect(node),
        };
        let route = Route {
            host: token().unwrap(),
            session: SessionId::generate(),
            generation: token().unwrap(),
        };
        connection
            .receive(MailFrame::Hello {
                host: route.host.clone(),
            })
            .unwrap();
        let listed = PeerInfo {
            space: None,
            target: route.target(),
            session_id: route.session,
            name: REMOTE_NODE.into(),
            handle: None,
            derived: false,
            cwd: PathBuf::from("/"),
            busy: false,
            blocked: false,
            inbound: InboundPolicy::Auto,
            topics: Vec::new(),
            broadcasts: false,
            groups: Vec::new(),
            status: None,
            agent: None,
        };
        connection
            .receive(MailFrame::Roster {
                spaces: Default::default(),
                peers: vec![listed],
            })
            .unwrap();
        (connection, frames, route)
    }

    fn listed(router: &MailRouter<MemoryMailStore>, route: &Route) -> Participant {
        router
            .participants()
            .into_iter()
            .find(|participant| participant.session == route.session)
            .unwrap()
    }

    fn welcome(frames: &flume::Receiver<MailFrame>) -> bool {
        match frames.try_recv().unwrap() {
            MailFrame::Welcome { control, .. } => control,
            frame => panic!("expected a welcome, got {frame:?}"),
        }
    }

    #[test_case(None ; "linked_without_a_gate")]
    #[test_case(Some(false) ; "gate_withholds_the_grant")]
    fn the_hub_changes_nothing_on_a_node_it_grants_no_control(grant: Option<bool>) {
        let (_directory, _host, _session, router) = own();
        let gate = grant.map(|granted| -> ControlGate { Arc::new(move || granted) });
        let (_connection, frames, route) = linked(&router, gate);
        assert!(!welcome(&frames));
        let read = listed(&router, &route);
        assert!(!read.control);
        assert_eq!(read.instance, instance_id(&route));

        let refused =
            future::block_on(router.change_membership(change(&read, "subscribe", PATTERN)));

        assert_eq!(refused.unwrap_err(), CONTROL_NOT_GRANTED);
        assert!(frames.is_empty());
    }

    /// The hub reads its grant again as each change goes out, so a grant
    /// taken away after the owner read the session stops the change.
    #[test]
    fn a_grant_taken_away_after_the_read_stops_the_change() {
        let (_directory, _host, _session, router) = own();
        let granted = Arc::new(AtomicBool::new(true));
        let gate: ControlGate = {
            let granted = Arc::clone(&granted);
            Arc::new(move || granted.load(Ordering::Relaxed))
        };
        let (_connection, frames, route) = linked(&router, Some(gate));
        assert!(welcome(&frames));
        let read = listed(&router, &route);
        assert!(read.control);
        granted.store(false, Ordering::Relaxed);

        let refused =
            future::block_on(router.change_membership(change(&read, "subscribe", PATTERN)));

        assert_eq!(refused.unwrap_err(), CONTROL_NOT_GRANTED);
        assert!(frames.is_empty());
    }

    /// The hub hands the node a change bound to the session's exact
    /// registration and the revision read, and answers the node's answer.
    /// One whose answer never comes may have applied.
    #[test_case(true ; "answered")]
    #[test_case(false ; "link_lost")]
    fn a_change_reaches_the_exact_registration(answered: bool) {
        let (_directory, _host, _session, router) = own();
        let (connection, frames, route) = linked(&router, Some(Arc::new(|| true)));
        welcome(&frames);
        let read = listed(&router, &route);
        let changing = smol::spawn({
            let (router, change) = (router.clone(), change(&read, "join", GROUP));
            async move { router.change_membership(change).await }
        });

        let MailFrame::Control {
            id,
            route: sent,
            revision,
            op,
        } = frames.recv().unwrap()
        else {
            panic!("expected a membership change");
        };
        assert_eq!(
            (sent, revision, op),
            (
                route.target(),
                read.revision.clone(),
                ControlOp::Join {
                    group: GROUP.into()
                }
            )
        );
        let applied = ControlApplied {
            revision: read.revision.clone(),
            changed: true,
            saved: ControlSave::Pending,
            save_error: None,
        };
        if answered {
            connection
                .receive(MailFrame::Controlled {
                    id,
                    result: Ok(applied.clone()),
                })
                .unwrap();
        } else {
            drop(connection);
        }
        let result = future::block_on(changing);

        match result {
            Ok(result) => assert_eq!((answered, result.applied), (true, applied)),
            Err(error) => assert_eq!((answered, error.as_str()), (false, CONTROL_UNANSWERED)),
        }
    }

    /// A node whose hub's welcome withheld control refuses a change the hub
    /// sends it all the same.
    #[test]
    fn a_node_refuses_a_change_its_welcome_did_not_grant() {
        let directory = directory();
        let host = PeerHost::unlinked_in(directory.path().to_owned(), Arc::default()).unwrap();
        let session = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        let (to_hub, at_hub) = flume::unbounded();
        let (to_node, at_node) = flume::unbounded();
        let node = SenderNode {
            id: REMOTE_NODE.into(),
            label: REMOTE_NODE.into(),
        };
        let _client = MailClient::attach(&host, node, false, to_hub, at_node, None);
        let revision = memberships(&lock(&session.0.state));

        to_node
            .send(MailFrame::Control {
                id: 1,
                route: session.0.route.target(),
                revision,
                op: ControlOp::Subscribe {
                    pattern: PATTERN.into(),
                },
            })
            .unwrap();
        let answer = future::block_on(async {
            loop {
                if let MailFrame::Controlled { result, .. } = at_hub.recv_async().await.unwrap() {
                    break result;
                }
            }
        });

        assert_eq!(answer.unwrap_err(), CONTROL_NOT_GRANTED);
        assert!(session.controls().topics.is_empty());
    }

    #[test]
    fn a_node_refuses_a_change_to_another_generation() {
        let directory = directory();
        let host = PeerHost::unlinked_in(directory.path().to_owned(), Arc::default()).unwrap();
        let session = host
            .register(descriptor(directory.path(), InboundPolicy::Auto))
            .unwrap();
        let mut route = session.0.route.clone();
        route.generation = token().unwrap();
        let revision = memberships(&lock(&session.0.state));

        let refused = future::block_on(host.control(
            &route.target(),
            &revision,
            ControlOp::Broadcasts { enabled: true },
        ));

        assert_eq!(refused.unwrap_err(), UNKNOWN_INSTANCE);
        assert!(!session.controls().broadcasts);
    }
}
