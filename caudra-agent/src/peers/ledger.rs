//! What a node asks of the message history and consumer groups its hub
//! keeps, which only the hub writes: the operations its mail frames carry
//! and their answers. Each names the session it acts for by route, which the
//! hub attests by the host token of the channel it arrives on.

use std::sync::{Arc, Weak};

use caudra_config::InboundPolicy;
use caudra_storage::id::SpaceId;
use caudra_storage::messages::{
    ChannelSummary, DeliveryRecord, HistoryVersion, StoredMessage, TopicSummary, WorkGroup,
    WorkItem, WorkOutcome, WorkState,
};
use futures_lite::future;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::commission::{CommissionAnswer, CommissionOp};
use super::mail::{LedgerFuture, MailFrame, MailLink, encode, fit_list};
use super::{
    HostInner, NO_HUB, PublishReceipt, Route, SendFailure, SendFailureKind, SkippedWork,
    WorkAction, push_roster,
};

pub(super) const UNEXPECTED_ANSWER: &str = "The messaging hub's answer does not match the request";

/// An operation on the hub's consumer groups for one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkOp {
    /// Fails unless every group in `groups` exists.
    Check {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        space: Option<SpaceId>,
        groups: Vec<String>,
    },
    Groups,
    /// Leases the oldest item of `groups` that `admission` admits.
    Claim {
        name: String,
        handle: Option<String>,
        groups: Vec<String>,
        admission: WorkAdmission,
    },
    /// Returns a claim no turn took in to the queue.
    Release {
        work: String,
        token: String,
    },
    Renew {
        work: String,
        token: String,
    },
    /// Reports under the claim's `token`, or as the item's last owner
    /// without one.
    Finish {
        work: String,
        token: Option<String>,
        outcome: WorkOutcome,
    },
    Pause {
        work: String,
        token: String,
        stopped: bool,
        reason: String,
    },
    /// The session's items in `states`, newest first.
    Owned {
        states: Vec<WorkState>,
        limit: u32,
    },
    /// Pending items of `groups` that `admission` passes over, by group and reason.
    Skipped {
        groups: Vec<String>,
        admission: WorkAdmission,
    },
    /// The stamp of the latest change to any item.
    Cursor,
    /// Items the session's publications queued that changed after `after`,
    /// oldest change first.
    Published {
        after: u64,
        limit: u32,
    },
    /// What a person does to an item, whichever member it was queued for.
    Manage {
        work: String,
        action: WorkAction,
    },
    /// One item, for a test of the hub's records.
    #[cfg(debug_assertions)]
    Item {
        work: String,
    },
}

impl WorkOp {
    /// Carries the token of a lease, which proves that the hub gave the
    /// session the work. The hub takes it from a session it no longer lists,
    /// so a closed session can still return or pause its work.
    pub(super) fn leased(&self) -> bool {
        matches!(
            self,
            Self::Release { .. }
                | Self::Renew { .. }
                | Self::Pause { .. }
                | Self::Finish { token: Some(_), .. }
        )
    }
}

/// What a member's inbound policy admits, which the hub applies to the work
/// it offers and the member checks again on what it receives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkAdmission {
    pub(super) inbound: InboundPolicy,
    /// The member screens what it takes, so `auto` lets it take a script's
    /// work, which it parks for its owner unless screening finds it clean.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) screens: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkAnswer {
    Done,
    Groups {
        groups: Vec<WorkGroup>,
    },
    /// The claimed item and the token every later transition of it needs.
    Claimed {
        claim: Option<Box<WorkClaim>>,
    },
    Renewed {
        until_ms: u64,
    },
    Item {
        item: Box<WorkItem>,
    },
    Paused {
        state: WorkState,
    },
    /// `cut` once the oldest were left out to fit a frame.
    Items {
        items: Vec<WorkItem>,
        cut: bool,
    },
    Skipped {
        skipped: Vec<SkippedWork>,
    },
    Cursor {
        changed: u64,
    },
    Managed {
        item: Box<WorkItem>,
        repeats_claims: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkClaim {
    pub item: WorkItem,
    pub token: String,
    /// A person retried the item after content screening parked it, which
    /// releases it to a member with its caution.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub released: bool,
}

/// Why the hub did not run an operation: it refused the change, could not be
/// reached or did not know the node yet, or was reached but cannot serve it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "failure", rename_all = "snake_case", deny_unknown_fields)]
pub enum LedgerFailure {
    Refused {
        reason: String,
    },
    /// The link to the hub is down, or the hub has not heard from this node
    /// yet: the same operation may get through once it is back.
    Unavailable {
        reason: String,
    },
    /// The hub keeps no history, or its storage failed: sending the same
    /// operation again is not expected to get through.
    Failed {
        reason: String,
    },
}

impl LedgerFailure {
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self::Unavailable {
            reason: reason.into(),
        }
    }

    pub fn failed(reason: impl Into<String>) -> Self {
        Self::Failed {
            reason: reason.into(),
        }
    }

    pub fn reason(self) -> String {
        match self {
            Self::Refused { reason } | Self::Unavailable { reason } | Self::Failed { reason } => {
                reason
            }
        }
    }
}

/// A read of the hub's message history for one session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "read", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryRead {
    /// The newest message on each topic `patterns` match that the session
    /// neither sent nor saw, newest first.
    Unseen {
        patterns: Vec<String>,
        limit: u32,
    },
    Directory,
    /// Messages on every stored topic `pattern` matches, or on broadcasts
    /// without one, newest first.
    Topics {
        pattern: Option<String>,
        before: Option<i64>,
        limit: u32,
    },
    /// Every topic, the broadcasts, and the session's direct conversations.
    Channels,
    /// A page of one channel with every recipient's outcome.
    Page {
        channel: ChannelRead,
        before: Option<i64>,
        limit: u32,
    },
    /// The root and replies, newest first, of the topic thread of the
    /// message `sender_route` sent as `message_id`.
    Thread {
        sender_route: String,
        message_id: String,
        before: Option<i64>,
        limit: u32,
    },
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "channel", rename_all = "snake_case", deny_unknown_fields)]
pub enum ChannelRead {
    Topic {
        topic: String,
    },
    Broadcast,
    /// The session's direct conversation with the session `peer`.
    Direct {
        peer: String,
    },
    /// The thread on `topic` whose root has sequence number `root`.
    Thread {
        topic: String,
        root: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryAnswer {
    /// `cut` once the oldest were left out to fit a frame.
    Messages {
        messages: Vec<StoredMessage>,
        cut: bool,
    },
    Directory {
        topics: Vec<TopicSummary>,
    },
    Channels {
        channels: Vec<ChannelSummary>,
    },
    Page {
        messages: Vec<StoredMessage>,
        deliveries: Vec<DeliveryRecord>,
        cut: bool,
    },
    /// A page of a thread, with its root; none when the history keeps no
    /// topic thread of the message read.
    Thread {
        root: Option<Box<StoredMessage>>,
        messages: Vec<StoredMessage>,
        cut: bool,
    },
    Version {
        version: HistoryVersion,
    },
}

/// What a session reports of a message it received, which the hub records
/// without answering.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "note", rename_all = "snake_case", deny_unknown_fields)]
pub enum HistoryNote {
    /// The message reached `status` for the session.
    Reached {
        sender_route: String,
        message_id: String,
        name: String,
        handle: Option<String>,
        status: String,
        reason: Option<String>,
    },
    /// The session's cursor on the message's topic moves to it.
    Seen {
        sender_route: String,
        message_id: String,
    },
}

/// Why the hub recorded and sent no publication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishRefusal {
    pub kind: PublishRefusalKind,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublishRefusalKind {
    Refused,
    RateLimited,
    GroupFull,
    Unavailable,
}

impl PublishRefusal {
    pub fn new(kind: PublishRefusalKind, reason: impl Into<String>) -> Self {
        Self {
            kind,
            reason: reason.into(),
        }
    }
}

impl From<PublishRefusal> for SendFailure {
    fn from(refusal: PublishRefusal) -> Self {
        let kind = match refusal.kind {
            PublishRefusalKind::Refused => SendFailureKind::Refused,
            PublishRefusalKind::RateLimited => SendFailureKind::RateLimited,
            PublishRefusalKind::GroupFull => SendFailureKind::GroupFull,
            PublishRefusalKind::Unavailable => SendFailureKind::Unavailable,
        };
        Self::new(kind, refusal.reason)
    }
}

/// Answers a publication, its queued work with it.
pub type Publication = Result<Box<PublishReceipt>, PublishRefusal>;

/// Where a session's history and work operations go: the hub its host is
/// linked to, for the session `route` names.
#[derive(Clone)]
pub(super) struct Ledger {
    host: Weak<HostInner>,
    route: String,
}

impl Ledger {
    pub(super) fn new(host: &Arc<HostInner>, route: &Route) -> Self {
        Self {
            host: Arc::downgrade(host),
            route: route.target(),
        }
    }

    fn request<T: Send + 'static>(
        &self,
        send: impl FnOnce(&dyn MailLink, String) -> LedgerFuture<T> + Send + 'static,
    ) -> LedgerFuture<T> {
        let Some((link, pushed)) = self.host.upgrade().and_then(|host| host.mail()) else {
            return Box::pin(future::ready(Err(LedgerFailure::unavailable(NO_HUB))));
        };
        let route = self.route.clone();
        if let Some(pushed) = pushed {
            let host = self.host.clone();
            return Box::pin(async move {
                push_roster(&host, link.as_ref(), &pushed).await;
                send(link.as_ref(), route).await
            });
        }
        send(link.as_ref(), route)
    }

    /// Sends an `op` on a lease before this returns, so the hub hears a pause
    /// before anything the cancelled turn says next. The hub needs no roster
    /// for it. Any other `op` waits until the hub heard this host's roster.
    pub(super) fn work(&self, op: WorkOp) -> LedgerFuture<WorkAnswer> {
        if op.leased()
            && let Some((link, _)) = self.host.upgrade().and_then(|host| host.mail())
        {
            return link.work(self.route.clone(), op);
        }
        self.request(move |link, route| link.work(route, op))
    }

    /// [`Self::work`] for a change that already happened here, whose
    /// failure is only logged.
    pub(super) fn report(&self, op: WorkOp) {
        let working = self.work(op);
        smol::spawn(async move {
            if let Err(failure) = working.await {
                warn!(reason = %failure.reason(), "the messaging hub did not record a work change");
            }
        })
        .detach();
    }

    pub(super) fn recall(&self, read: HistoryRead) -> LedgerFuture<HistoryAnswer> {
        self.request(move |link, route| link.recall(route, read))
    }

    pub(super) fn commission(&self, op: CommissionOp) -> LedgerFuture<CommissionAnswer> {
        self.request(move |link, route| link.commission(route, op))
    }

    pub(super) fn note(&self, note: HistoryNote) {
        if let Some((link, _)) = self.host.upgrade().and_then(|host| host.mail()) {
            link.note(self.route.clone(), note);
        }
    }
}

/// The value `pick` takes from the hub's `answer`, as a reason when the hub
/// refused, could not answer, or answered something else.
pub(super) fn picked<A, T>(
    answer: Result<A, LedgerFailure>,
    pick: impl FnOnce(A) -> Option<T>,
) -> Result<T, String> {
    pick(answer.map_err(LedgerFailure::reason)?).ok_or_else(|| UNEXPECTED_ANSWER.into())
}

impl WorkAnswer {
    /// Leaves the oldest items out until the answer to call `id` fits one frame.
    pub(super) fn fit(&mut self, id: u64) {
        if let Self::Items { items, cut } = self {
            let total = items.len();
            fit_list(items, |items| MailFrame::Worked {
                id,
                result: Ok(Box::new(Self::Items { items, cut: true })),
            });
            *cut |= items.len() < total;
        }
    }
}

impl HistoryAnswer {
    /// Leaves the oldest messages out until the answer to call `id` fits one frame.
    pub(super) fn fit(&mut self, id: u64) {
        let frame = |answer: Self| MailFrame::Recalled {
            id,
            result: Ok(Box::new(answer)),
        };
        match self {
            Self::Messages { messages, cut } => {
                let total = messages.len();
                fit_list(messages, |messages| {
                    frame(Self::Messages {
                        messages,
                        cut: true,
                    })
                });
                *cut |= messages.len() < total;
            }
            Self::Thread {
                root,
                messages,
                cut,
            } => {
                let total = messages.len();
                fit_list(messages, |messages| {
                    frame(Self::Thread {
                        root: root.clone(),
                        messages,
                        cut: true,
                    })
                });
                *cut |= messages.len() < total;
            }
            Self::Page {
                messages,
                deliveries,
                cut,
            } => {
                let total = messages.len();
                while encode(&frame(Self::Page {
                    messages: messages.clone(),
                    deliveries: deliveries.clone(),
                    cut: true,
                }))
                .is_err()
                    && messages.pop().is_some()
                {
                    let kept: Vec<i64> = messages.iter().map(|message| message.seq).collect();
                    deliveries.retain(|delivery| kept.contains(&delivery.seq));
                }
                *cut |= messages.len() < total;
            }
            Self::Directory { .. } | Self::Channels { .. } | Self::Version { .. } => {}
        }
    }
}
