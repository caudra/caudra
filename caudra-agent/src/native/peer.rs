//! A session's peer registration as a link follows it: the state its tab shows, sent each time
//! it changed with what became of the session's group work since, and the reads a remote tab
//! asks of the host's registration. The registration stays the host's: a copy only shows it.

use std::collections::HashSet;
use std::mem;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use arc_swap::ArcSwapOption;
use caudra_automation::event::WorkOutcome;
use caudra_config::InboundPolicy;
use caudra_providers::{PeerAudience, PeerScreening};
use caudra_storage::id::{AgentId, SessionId};
use caudra_storage::messages::{GroupPolicy, WorkCounts};
use caudra_storage::sessions::StoredPeerControls;
use futures_lite::future::{self, Boxed};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(test)]
use strum::VariantNames;

use super::frame::NativeError;
use super::host::WirePeerDescriptor;
use super::project::Project;
use super::unproject::FromWire;
use crate::peers::{
    AssignedWork, ChannelMessage, ChannelPage, ChannelSummary, HeldMessageSummary, HeldReview,
    HistoryVersion, ManagedWork, MessageChannel, NO_PEER, PeerAnswer, PeerCommand, PeerDecision,
    PeerDecisionResult, PeerDescriptor, PeerInboxSnapshot, PeerInfo, PeerReviewToken, PeerSession,
    PeerSummary, PolicyHold, RecipientStatus, STALE_REVIEW, SkippedWork, WorkAction, WorkGroup,
    WorkNotice, WorkPause, WorkReported, WorkTap,
};
use crate::session::peer_steward::PeerSlot;

const UNEXPECTED_ANSWER: &str = "The host answered a peer read with another read's answer";

wire_struct!(
    #[derive(PartialEq)]
    WireHeldMessage from HeldMessageSummary {
    message_id: String,
    sender_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sender_machine: Option<String>,
    reply_target: String,
    external: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ingress_token: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    external_hold: bool,
    workspace: Option<PathBuf>,
    mode: String,
    audience: PeerAudience,
    reason: String,
    epoch: u64,
    approval_blocker: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    hub_queued: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    screening: Option<PeerScreening>,
});

wire_struct!(
    #[derive(PartialEq)]
    WirePeerInbox from PeerInboxSnapshot {
    messages: Vec<WireHeldMessage>,
    inbound: InboundPolicy,
    inbound_override: Option<InboundPolicy>,
    project_floor: InboundPolicy,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<AgentId>,
    #[serde(default, skip_serializing_if = "is_zero")]
    unsettled: usize,
});

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// What a tab shows of the session's registration, as the host last read it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WirePeerState {
    /// Moves each time the session registers again, so a copy starts its view of it afresh.
    pub registration: u64,
    pub descriptor: WirePeerDescriptor,
    pub controls: StoredPeerControls,
    /// The messaging name the registration answers to.
    pub handle: Option<String>,
    pub held_count: usize,
    pub has_pending: bool,
    pub inbox: Result<WirePeerInbox, String>,
}

wire_struct!(
    #[derive(PartialEq)]
    WireWorkNotice from WorkNotice {
    text: String,
    stop: bool,
});

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WireWorkPause from WorkPause {
        CompletionRequired,
        Cancelled,
        TurnLimit,
        TurnFailed,
        SessionClosed,
        Manual,
    }
);

wire_struct!(
    #[derive(PartialEq)]
    WireWorkReported from WorkReported {
    group: String,
    work: String,
    outcome: WorkOutcome,
    pause: Option<WireWorkPause>,
    detail: Option<String>,
});

/// The session's registration each time it changed since the link last sent it, and what
/// became of its group work since, which the link took for its client alone.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WirePeerFrame {
    /// `None` once the session has no registration.
    pub state: Option<WirePeerState>,
    pub notices: Vec<WireWorkNotice>,
    pub reports: Vec<WireWorkReported>,
}

/// A held message as a review shows it, with the id the host keeps the review's token under.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WireHeldReview {
    pub summary: WireHeldMessage,
    pub text: String,
    pub token: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WireMessageChannel {
    Topic {
        topic: String,
    },
    Broadcast,
    /// The session's direct conversation with the session `peer` names.
    Direct {
        peer: String,
    },
}

impl Project for MessageChannel {
    type Wire = WireMessageChannel;

    fn project(&self) -> WireMessageChannel {
        match self {
            Self::Topic(topic) => WireMessageChannel::Topic {
                topic: topic.clone(),
            },
            Self::Broadcast => WireMessageChannel::Broadcast,
            Self::Direct(peer) => WireMessageChannel::Direct { peer: peer.clone() },
        }
    }
}

impl FromWire for MessageChannel {
    fn from_wire(wire: WireMessageChannel) -> Result<Self, NativeError> {
        Ok(match wire {
            WireMessageChannel::Topic { topic } => Self::Topic(topic),
            WireMessageChannel::Broadcast => Self::Broadcast,
            WireMessageChannel::Direct { peer } => Self::Direct(peer),
        })
    }
}

wire_struct!(
    #[derive(PartialEq)]
    WireChannelSummary from ChannelSummary {
    channel: WireMessageChannel,
    name: Option<String>,
    handle: Option<String>,
    count: u64,
    last_seq: i64,
    last_ms: u64,
});

wire_struct!(
    #[derive(PartialEq)]
    WireRecipientStatus from RecipientStatus {
    name: Option<String>,
    handle: Option<String>,
    own: bool,
    status: String,
    reason: Option<String>,
});

wire_struct!(
    #[derive(PartialEq)]
    WireChannelMessage from ChannelMessage {
    seq: i64,
    audience: PeerAudience,
    sender_name: String,
    sender_handle: Option<String>,
    external: bool,
    own: bool,
    sent_ms: u64,
    text: String,
    replies: u64,
    recipients: Vec<WireRecipientStatus>,
});

wire_struct!(
    #[derive(PartialEq)]
    WireChannelPage from ChannelPage {
    channel: WireMessageChannel,
    messages: Vec<WireChannelMessage>,
    before: Option<i64>,
});

wire_struct!(
    #[derive(PartialEq)]
    WireGroupPolicy from GroupPolicy {
    concurrency: u32,
    max_attempts: u32,
    max_backlog: u32,
});

wire_struct!(
    #[derive(PartialEq)]
    WireWorkCounts from WorkCounts {
    pending: u64,
    active: u64,
    paused: u64,
    completed: u64,
    failed: u64,
    cancelled: u64,
});

wire_struct!(
    #[derive(PartialEq)]
    WireWorkGroup from WorkGroup {
    name: String,
    patterns: Vec<String>,
    policy: WireGroupPolicy,
    paused: bool,
    created_ms: u64,
    counts: WireWorkCounts,
});

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WirePolicyHold from PolicyHold { Policy, Script }
);

wire_struct!(
    #[derive(PartialEq)]
    WireSkippedWork from SkippedWork {
    group: String,
    hold: WirePolicyHold,
    count: u64,
});

wire_struct!(
    #[derive(PartialEq)]
    WireManagedWork from ManagedWork {
    item: AssignedWork,
    repeats_claims: bool,
});

/// What a remote tab reads of the host session's registration.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WirePeerRead {
    /// A held message, reviewed so a person may approve or reject it.
    Review {
        message_id: String,
    },
    HistoryVersion,
    Channels,
    Page {
        channel: WireMessageChannel,
        before: Option<i64>,
        limit: usize,
    },
    /// The thread on `topic` whose root has sequence number `root`, answered as a page.
    Thread {
        topic: String,
        root: i64,
        before: Option<i64>,
        limit: usize,
    },
    /// The live directory: its sessions with a messaging name, else every one.
    Directory {
        named: bool,
    },
    OwnedWork,
    SkippedWork,
    ConsumerGroups,
}

/// What a read of the host session's registration answered.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WirePeerAnswer {
    Review { review: WireHeldReview },
    HistoryVersion { version: HistoryVersion },
    Channels { channels: Vec<WireChannelSummary> },
    Page { page: WireChannelPage },
    Named { peers: Vec<PeerSummary> },
    Listed { peers: Vec<PeerInfo> },
    OwnedWork { work: Vec<AssignedWork> },
    SkippedWork { skipped: Vec<WireSkippedWork> },
    ConsumerGroups { groups: Vec<WireWorkGroup> },
    Done,
    Decided { result: WirePeerDecisionResult },
    Managed { managed: WireManagedWork },
}

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WirePeerDecision from PeerDecision { Approve, Reject }
);

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WirePeerDecisionResult from PeerDecisionResult { Queued, Rejected }
);

wire_unit_enum!(
    #[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
    WireWorkAction from WorkAction { Retry, Pause, Cancel }
);

/// What a remote tab asks of the host session's registration, as the session's own tab does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[cfg_attr(test, derive(VariantNames), strum(serialize_all = "snake_case"))]
pub enum WirePeerCommand {
    /// Decides the held message of the review the host keeps under `token`.
    Decide {
        token: u64,
        decision: WirePeerDecision,
    },
    SetInbound {
        policy: InboundPolicy,
    },
    SetSubscriptions {
        topics: Vec<String>,
        broadcasts: bool,
    },
    CatchUp,
    JoinGroup {
        group: String,
    },
    LeaveGroup {
        group: String,
    },
    ManageWork {
        work: String,
        action: WireWorkAction,
    },
}

impl WirePeerCommand {
    /// `command` as a remote tab sends it. A review its host never kept is stale there.
    pub fn of(command: PeerCommand) -> Result<Self, String> {
        Ok(match command {
            PeerCommand::Decide { token, decision } => Self::Decide {
                token: token.host_id().ok_or(STALE_REVIEW)?,
                decision: decision.project(),
            },
            PeerCommand::SetInbound(policy) => Self::SetInbound { policy },
            PeerCommand::SetSubscriptions { topics, broadcasts } => {
                Self::SetSubscriptions { topics, broadcasts }
            }
            PeerCommand::CatchUp => Self::CatchUp,
            PeerCommand::JoinGroup(group) => Self::JoinGroup { group },
            PeerCommand::LeaveGroup(group) => Self::LeaveGroup { group },
            PeerCommand::ManageWork { work, action } => Self::ManageWork {
                work,
                action: action.project(),
            },
        })
    }

    /// The command the host runs, a review's token found by `kept` under its id.
    pub fn command(
        self,
        kept: impl FnOnce(u64) -> Option<PeerReviewToken>,
    ) -> Result<PeerCommand, String> {
        let unread = |error: NativeError| error.to_string();
        Ok(match self {
            Self::Decide { token, decision } => PeerCommand::Decide {
                token: kept(token).ok_or(STALE_REVIEW)?,
                decision: PeerDecision::from_wire(decision).map_err(unread)?,
            },
            Self::SetInbound { policy } => PeerCommand::SetInbound(policy),
            Self::SetSubscriptions { topics, broadcasts } => {
                PeerCommand::SetSubscriptions { topics, broadcasts }
            }
            Self::CatchUp => PeerCommand::CatchUp,
            Self::JoinGroup { group } => PeerCommand::JoinGroup(group),
            Self::LeaveGroup { group } => PeerCommand::LeaveGroup(group),
            Self::ManageWork { work, action } => PeerCommand::ManageWork {
                work,
                action: WorkAction::from_wire(action).map_err(unread)?,
            },
        })
    }
}

impl From<PeerAnswer> for WirePeerAnswer {
    fn from(answer: PeerAnswer) -> Self {
        match answer {
            PeerAnswer::Done => Self::Done,
            PeerAnswer::Decided(result) => Self::Decided {
                result: result.project(),
            },
            PeerAnswer::Managed(managed) => Self::Managed {
                managed: managed.project(),
            },
        }
    }
}

impl WirePeerAnswer {
    /// What the host's registration made of a command, as the session's own tab reads it.
    pub fn command_answer(self) -> Result<PeerAnswer, String> {
        let unread = |error: NativeError| error.to_string();
        match self {
            Self::Done => Ok(PeerAnswer::Done),
            Self::Decided { result } => PeerDecisionResult::from_wire(result)
                .map(PeerAnswer::Decided)
                .map_err(unread),
            Self::Managed { managed } => ManagedWork::from_wire(managed)
                .map(PeerAnswer::Managed)
                .map_err(unread),
            _ => Err(UNEXPECTED_ANSWER.to_owned()),
        }
    }
}

impl WirePeerRead {
    /// What `peer` answers, a review's token kept by `keep` under the id it answers. A
    /// directory leaves out the sessions `hidden` answers, which only a directory reads.
    pub async fn answer<Hidden: Future<Output = Result<HashSet<SessionId>, String>>>(
        self,
        peer: &PeerSession,
        keep: impl FnOnce(PeerReviewToken) -> u64,
        hidden: impl FnOnce() -> Hidden,
    ) -> Result<WirePeerAnswer, String> {
        Ok(match self {
            Self::Review { message_id } => {
                let review = peer.review_held(&message_id)?;
                WirePeerAnswer::Review {
                    review: WireHeldReview {
                        summary: review.summary.project(),
                        text: review.text,
                        token: keep(review.token),
                    },
                }
            }
            Self::HistoryVersion => WirePeerAnswer::HistoryVersion {
                version: peer.history_version().await?,
            },
            Self::Channels => WirePeerAnswer::Channels {
                channels: peer.message_channels().await?.project(),
            },
            Self::Page {
                channel,
                before,
                limit,
            } => WirePeerAnswer::Page {
                page: peer
                    .channel_messages(
                        MessageChannel::from_wire(channel).map_err(|error| error.to_string())?,
                        before,
                        limit,
                    )
                    .await?
                    .project(),
            },
            Self::Thread {
                topic,
                root,
                before,
                limit,
            } => WirePeerAnswer::Page {
                page: peer
                    .thread_messages(topic, root, before, limit)
                    .await?
                    .project(),
            },
            Self::Directory { named: true } => WirePeerAnswer::Named {
                peers: peer.list_named_without(&hidden().await?).await?,
            },
            Self::Directory { named: false } => {
                let hidden = hidden().await?;
                let mut peers = peer.list().await?;
                peers.retain(|peer| !hidden.contains(&peer.session_id));
                WirePeerAnswer::Listed { peers }
            }
            Self::OwnedWork => WirePeerAnswer::OwnedWork {
                work: peer.owned_work().await?,
            },
            Self::SkippedWork => WirePeerAnswer::SkippedWork {
                skipped: peer.skipped_work().await?.project(),
            },
            Self::ConsumerGroups => WirePeerAnswer::ConsumerGroups {
                groups: peer.consumer_groups().await?.project(),
            },
        })
    }
}

/// The registration a link follows, with the tap it takes the registration's work from.
struct Followed {
    peer: PeerSession,
    tap: WorkTap,
}

/// The session's registration as one link follows it: the state it last sent, which its
/// client holds until the next, and the work outcomes it takes for that client alone.
pub struct PeerFeed {
    slot: PeerSlot,
    followed: Option<Followed>,
    registrations: u64,
    /// The state last sent, `None` while the client holds none, as a copy does until the
    /// first frame.
    sent: Option<Value>,
}

impl PeerFeed {
    pub fn new(slot: PeerSlot) -> Self {
        let mut feed = Self {
            slot,
            followed: None,
            registrations: 0,
            sent: None,
        };
        feed.follow();
        feed
    }

    /// Resolves once the registration or its work changed in a way the link has yet to send.
    /// Never resolves while the session never registered.
    pub async fn woken(&mut self) {
        let registered = self.slot.changed();
        let changed = self
            .followed
            .as_ref()
            .map(|followed| (followed.peer.notified(), followed.tap.logged()));
        if self.owes() {
            return;
        }
        match changed {
            Some((notified, logged)) => {
                future::or(registered, future::or(notified, logged)).await;
            }
            None => registered.await,
        }
    }

    /// The frame, when the registration changed since the link last sent it, or its work moved.
    pub fn frame(&mut self) -> Option<WirePeerFrame> {
        self.follow();
        let state = self.state();
        let (notices, reports) = self
            .followed
            .as_ref()
            .map(|followed| followed.tap.take())
            .unwrap_or_default();
        let shown = shown(&state);
        let changed = match &self.sent {
            Some(sent) => *sent != shown,
            None => state.is_some(),
        };
        if !changed && notices.is_empty() && reports.is_empty() {
            return None;
        }
        self.sent = Some(shown);
        Some(WirePeerFrame {
            state,
            notices: notices.project(),
            reports: reports.project(),
        })
    }

    /// Follows the registration the session has now, tapping a new one's work.
    fn follow(&mut self) {
        let current = self.slot.current();
        let followed = match (&self.followed, &current) {
            (Some(followed), Some(current)) => followed.peer.is(current),
            (None, None) => true,
            _ => false,
        };
        if followed {
            return;
        }
        self.followed = current.map(|peer| {
            self.registrations += 1;
            Followed {
                tap: peer.tap_work(),
                peer,
            }
        });
    }

    fn owes(&mut self) -> bool {
        self.follow();
        let unsent = match &self.sent {
            Some(sent) => *sent != shown(&self.state()),
            None => self.followed.is_some(),
        };
        unsent
            || self
                .followed
                .as_ref()
                .is_some_and(|followed| followed.tap.pending())
    }

    fn state(&self) -> Option<WirePeerState> {
        let peer = &self.followed.as_ref()?.peer;
        Some(WirePeerState {
            registration: self.registrations,
            descriptor: peer.descriptor().project(),
            controls: peer.controls(),
            handle: peer.handle(),
            held_count: peer.held_count(),
            has_pending: peer.has_pending(),
            inbox: peer.inbox_snapshot().map(|inbox| inbox.project()),
        })
    }
}

/// `state` as its client reads it, to tell whether it changed.
fn shown(state: &Option<WirePeerState>) -> Value {
    serde_json::to_value(state).unwrap_or_default()
}

/// The host's registration as a copy shows it.
#[derive(Debug, Clone)]
pub struct PeerCopy {
    pub registration: u64,
    pub descriptor: PeerDescriptor,
    pub controls: StoredPeerControls,
    pub handle: Option<String>,
    pub held_count: usize,
    pub has_pending: bool,
    pub inbox: Result<PeerInboxSnapshot, String>,
}

impl PeerCopy {
    fn of(wire: WirePeerState) -> Result<Self, NativeError> {
        let WirePeerState {
            registration,
            descriptor,
            controls,
            handle,
            held_count,
            has_pending,
            inbox,
        } = wire;
        Ok(Self {
            registration,
            descriptor: PeerDescriptor::from_wire(descriptor)?,
            controls,
            handle,
            held_count,
            has_pending,
            inbox: match inbox {
                Ok(inbox) => Ok(PeerInboxSnapshot::from_wire(inbox)?),
                Err(error) => Err(error),
            },
        })
    }
}

impl WireHeldReview {
    /// The review as the tab holds it, its token naming the one the host keeps.
    fn held(self) -> Result<HeldReview, NativeError> {
        Ok(HeldReview {
            token: PeerReviewToken::hosted(self.summary.message_id.clone(), self.token),
            summary: HeldMessageSummary::from_wire(self.summary)?,
            text: self.text,
        })
    }
}

/// What a remote tab asks of its host's registration.
pub trait RemotePeerHost: Send + Sync {
    fn read(&self, read: WirePeerRead) -> Boxed<Result<WirePeerAnswer, String>>;
}

/// What a copy keeps of the host's registration: the state the link last sent, and the work
/// outcomes it sent since the tab last took them. Reads go to the host.
#[derive(Clone, Default)]
pub struct CopiedPeer(Arc<CopiedInner>);

#[derive(Default)]
struct CopiedInner {
    state: ArcSwapOption<PeerCopy>,
    work: Mutex<(Vec<WorkNotice>, Vec<WorkReported>)>,
    host: OnceLock<Arc<dyn RemotePeerHost>>,
}

impl CopiedPeer {
    /// Reads the host's registration through `host` from now on.
    pub fn serve(&self, host: Arc<dyn RemotePeerHost>) {
        let _ = self.0.host.set(host);
    }

    /// What the host answers `read`, as `take` reads it.
    async fn ask<T>(
        &self,
        read: WirePeerRead,
        take: impl FnOnce(WirePeerAnswer) -> Option<Result<T, NativeError>>,
    ) -> Result<T, String> {
        let host = self.0.host.get().ok_or(NO_PEER)?;
        let answer = host.read(read).await?;
        match take(answer) {
            Some(read) => read.map_err(|error| error.to_string()),
            None => Err(UNEXPECTED_ANSWER.to_owned()),
        }
    }

    pub async fn review_held(&self, message_id: &str) -> Result<HeldReview, String> {
        let read = WirePeerRead::Review {
            message_id: message_id.to_owned(),
        };
        self.ask(read, |answer| match answer {
            WirePeerAnswer::Review { review } => Some(review.held()),
            _ => None,
        })
        .await
    }

    pub async fn history_version(&self) -> Result<HistoryVersion, String> {
        self.ask(WirePeerRead::HistoryVersion, |answer| match answer {
            WirePeerAnswer::HistoryVersion { version } => Some(Ok(version)),
            _ => None,
        })
        .await
    }

    pub async fn message_channels(&self) -> Result<Vec<ChannelSummary>, String> {
        self.ask(WirePeerRead::Channels, |answer| match answer {
            WirePeerAnswer::Channels { channels } => Some(FromWire::from_wire(channels)),
            _ => None,
        })
        .await
    }

    pub async fn channel_messages(
        &self,
        channel: MessageChannel,
        before: Option<i64>,
        limit: usize,
    ) -> Result<ChannelPage, String> {
        let read = WirePeerRead::Page {
            channel: channel.project(),
            before,
            limit,
        };
        self.page(read).await
    }

    pub async fn thread_messages(
        &self,
        topic: String,
        root: i64,
        before: Option<i64>,
        limit: usize,
    ) -> Result<ChannelPage, String> {
        let read = WirePeerRead::Thread {
            topic,
            root,
            before,
            limit,
        };
        self.page(read).await
    }

    async fn page(&self, read: WirePeerRead) -> Result<ChannelPage, String> {
        self.ask(read, |answer| match answer {
            WirePeerAnswer::Page { page } => Some(ChannelPage::from_wire(page)),
            _ => None,
        })
        .await
    }

    pub async fn list_named(&self) -> Result<Vec<PeerSummary>, String> {
        self.ask(
            WirePeerRead::Directory { named: true },
            |answer| match answer {
                WirePeerAnswer::Named { peers } => Some(Ok(peers)),
                _ => None,
            },
        )
        .await
    }

    pub async fn list(&self) -> Result<Vec<PeerInfo>, String> {
        self.ask(
            WirePeerRead::Directory { named: false },
            |answer| match answer {
                WirePeerAnswer::Listed { peers } => Some(Ok(peers)),
                _ => None,
            },
        )
        .await
    }

    pub async fn owned_work(&self) -> Result<Vec<AssignedWork>, String> {
        self.ask(WirePeerRead::OwnedWork, |answer| match answer {
            WirePeerAnswer::OwnedWork { work } => Some(Ok(work)),
            _ => None,
        })
        .await
    }

    pub async fn skipped_work(&self) -> Result<Vec<SkippedWork>, String> {
        self.ask(WirePeerRead::SkippedWork, |answer| match answer {
            WirePeerAnswer::SkippedWork { skipped } => Some(FromWire::from_wire(skipped)),
            _ => None,
        })
        .await
    }

    pub async fn consumer_groups(&self) -> Result<Vec<WorkGroup>, String> {
        self.ask(WirePeerRead::ConsumerGroups, |answer| match answer {
            WirePeerAnswer::ConsumerGroups { groups } => Some(FromWire::from_wire(groups)),
            _ => None,
        })
        .await
    }

    /// The host's registration as the link last sent it, `None` while the session has none.
    pub fn current(&self) -> Option<Arc<PeerCopy>> {
        self.0.state.load_full()
    }

    /// The work outcomes the link sent since the last call, oldest first.
    pub fn take_work(&self) -> (Vec<WorkNotice>, Vec<WorkReported>) {
        let mut work = self.0.work.lock().unwrap_or_else(PoisonError::into_inner);
        (mem::take(&mut work.0), mem::take(&mut work.1))
    }

    pub fn take(&self, frame: WirePeerFrame) -> Result<(), NativeError> {
        let WirePeerFrame {
            state,
            notices,
            reports,
        } = frame;
        let state = state.map(PeerCopy::of).transpose()?;
        let notices = Vec::<WorkNotice>::from_wire(notices)?;
        let reports = Vec::<WorkReported>::from_wire(reports)?;
        self.0.state.store(state.map(Arc::new));
        let mut work = self.0.work.lock().unwrap_or_else(PoisonError::into_inner);
        work.0.extend(notices);
        work.1.extend(reports);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::pin::pin;

    use test_case::test_case;

    use super::*;
    use crate::DoneReason;
    use crate::peers::held_work;

    const NO_FRAME: &str = "the link owed its client the registration the session has";
    const WOKEN_LATE: &str =
        "a link waiting on its session must wake once the registration or its work changes";
    const SENT_TWICE: &str = "a link sends a registration it already sent";
    const SEEN_ONCE: &str =
        "each link must send each work outcome once, and the session's own tab still take it";
    const CLOSED_UNSEEN: &str = "a link must tell its client the session closed its registration";

    const MESSAGE: &str = "msg-1";
    const KEPT: u64 = 7;
    const DECIDED_ELSEWHERE: &str =
        "a remote tab's decision must name the review its host kept, and the host decide on it";

    #[test]
    fn a_decision_names_the_review_its_host_kept() {
        let token = PeerReviewToken::hosted(MESSAGE.into(), KEPT);
        let decide = |token| PeerCommand::Decide {
            token,
            decision: PeerDecision::Reject,
        };
        let mut named = None;

        let sent = WirePeerCommand::of(decide(token.clone())).unwrap();
        let run = sent.clone().command(|id| {
            named = Some(id);
            Some(token.clone())
        });

        assert_eq!(
            sent,
            WirePeerCommand::Decide {
                token: KEPT,
                decision: WirePeerDecision::Reject,
            },
            "{DECIDED_ELSEWHERE}"
        );
        assert_eq!(named, Some(KEPT), "{DECIDED_ELSEWHERE}");
        assert_eq!(run, Ok(decide(token)), "{DECIDED_ELSEWHERE}");
    }

    #[test]
    fn a_review_its_host_no_longer_keeps_is_stale() {
        let sent = WirePeerCommand::Decide {
            token: KEPT,
            decision: WirePeerDecision::Approve,
        };

        assert_eq!(sent.command(|_| None), Err(STALE_REVIEW.to_owned()));
    }

    #[test_case(PeerAnswer::Done ; "done")]
    #[test_case(PeerAnswer::Decided(PeerDecisionResult::Queued) ; "decided")]
    #[test_case(PeerAnswer::Managed(ManagedWork { item: owned(), repeats_claims: true }) ; "managed")]
    fn a_remote_tab_reads_what_its_hosts_registration_answered(answer: PeerAnswer) {
        assert_eq!(
            WirePeerAnswer::from(answer.clone()).command_answer(),
            Ok(answer)
        );
    }

    #[test]
    fn a_reads_answer_is_no_commands_answer() {
        let answer = WirePeerAnswer::OwnedWork {
            work: vec![owned()],
        };

        assert_eq!(answer.command_answer(), Err(UNEXPECTED_ANSWER.to_owned()));
    }

    fn owned() -> AssignedWork {
        AssignedWork {
            work: MESSAGE.into(),
            group: MESSAGE.into(),
            state: MESSAGE.into(),
            attempt: 1,
            max_attempts: 2,
            topic: None,
            publisher: MESSAGE.into(),
            reason: None,
            result: None,
        }
    }

    #[test]
    fn a_link_owes_a_session_that_never_registered_nothing() {
        assert!(PeerFeed::new(PeerSlot::default()).frame().is_none());
    }

    #[test]
    fn a_copy_shows_the_registration_its_host_has() {
        smol::block_on(async {
            let held = held_work().await;
            let mut feed = PeerFeed::new(PeerSlot::holding(held.worker.clone()));
            let copy = CopiedPeer::default();

            copy.take(feed.frame().expect(NO_FRAME)).unwrap();

            let copied = copy.current().expect(NO_FRAME);
            let peer = &held.worker;
            assert_eq!(
                (
                    copied.descriptor.session_id,
                    &copied.controls,
                    &copied.handle,
                    copied.held_count,
                    copied.has_pending,
                    &copied.inbox,
                ),
                (
                    peer.session_id(),
                    &peer.controls(),
                    &peer.handle(),
                    peer.held_count(),
                    peer.has_pending(),
                    &peer.inbox_snapshot(),
                )
            );
            assert!(feed.frame().is_none(), "{SENT_TWICE}");
        });
    }

    /// R-CPEER: two links on one session each send each work outcome once, and the session's
    /// own tab still takes it.
    #[test]
    fn each_link_sends_each_work_outcome_once_beside_the_sessions_own_tab() {
        smol::block_on(async {
            let held = held_work().await;
            let slot = PeerSlot::holding(held.worker.clone());
            let mut links = [PeerFeed::new(slot.clone()), PeerFeed::new(slot)];
            for link in &mut links {
                link.frame().expect(NO_FRAME);
            }

            held.worker.settle_work(Some(DoneReason::EndTurn)).await;

            let own = (
                held.worker.take_work_notices(),
                held.worker.take_work_reports(),
            );
            let copies: Vec<_> = links
                .iter_mut()
                .map(|link| {
                    let copy = CopiedPeer::default();
                    copy.take(link.frame().expect(SEEN_ONCE)).unwrap();
                    assert!(link.frame().is_none(), "{SEEN_ONCE}");
                    copy.take_work()
                })
                .collect();
            assert_eq!((own.0.len(), own.1.len()), (1, 1), "{SEEN_ONCE}");
            assert_eq!(copies, [own.clone(), own], "{SEEN_ONCE}");
        });
    }

    /// A link that sent everything waits, and wakes the moment the registration or its work
    /// changes, though nothing else on the link moves.
    #[test_case(true ; "work")]
    #[test_case(false ; "registration")]
    fn a_waiting_link_wakes_once_its_registration_changes(work: bool) {
        smol::block_on(async {
            let held = held_work().await;
            let mut feed = PeerFeed::new(PeerSlot::holding(held.worker.clone()));
            feed.frame().expect(NO_FRAME);
            let mut woken = pin!(feed.woken());
            let waited = future::poll_once(&mut woken).await.is_none();

            if work {
                held.worker.settle_work(Some(DoneReason::EndTurn)).await;
            } else {
                held.worker.set_inbound(InboundPolicy::Refuse).unwrap();
            }
            let changed = future::poll_once(&mut woken).await.is_some();

            assert_eq!((waited, changed), (true, true), "{WOKEN_LATE}");
        });
    }

    #[test]
    fn a_link_tells_its_client_once_the_session_closes_its_registration() {
        smol::block_on(async {
            let held = held_work().await;
            let slot = PeerSlot::holding(held.worker.clone());
            let mut feed = PeerFeed::new(slot.clone());
            let copy = CopiedPeer::default();
            copy.take(feed.frame().expect(NO_FRAME)).unwrap();

            slot.close();
            feed.woken().await;
            copy.take(feed.frame().expect(CLOSED_UNSEEN)).unwrap();

            assert!(copy.current().is_none(), "{CLOSED_UNSEEN}");
        });
    }
}
