//! Hooks in agent messaging. The runtime replies, settles, gives back, releases and
//! reads the work the session published through a [`Messaging`], which [`PeerSession`]
//! implements, while the session's [`Observer`] turns each message the session receives into
//! `message_received` events, and the hub's outcome mail into `commission_finished` ones. The
//! observer runs under the session's state lock: it reads the snapshot of armed triggers the
//! actor last published, never blocks, and only `try_send`s to the actor.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use arc_swap::ArcSwap;
use caudra_hooks::event::{
    Admission, Audience, CommissionFinishedDetail, Delivery, Event, EventDetail,
    MAX_COMMISSION_EVIDENCE, MAX_COMMISSION_TEXT_BYTES, MessageDetail, MessageThread, SenderKind,
    cap_text,
};
use caudra_hooks::host::{
    ActionReply, Failure, FailureKind, HostError, HostResult, SendReceipt, SendStatus,
};
use caudra_hooks::matcher::first_match;
use caudra_hooks::meta::Trigger;
use caudra_hooks::untrusted::Untrusted;
use caudra_providers::PeerAudience;
use thiserror::Error;

use super::entry::HookEntry;
use super::handle::Command;
use super::manager::{Topics, spelled};
use crate::peers::{
    FinishedCommission, HistoryVersion, MessageKey, MessageObserver, ObservedMessage,
    ObservedSender, PeerSession, RequestIdentity, STATUS_CONSUMED, STATUS_HELD, STATUS_QUEUED,
    SendFailure, SendFailureKind, SendOrigin, SendReceipt as PeerSendReceipt, StoredDelivery,
    WorkCursor, WorkItem,
};

const EVENT_KEY_SEPARATOR: char = ':';
const COMMISSION_KEY_PREFIX: &str = "commission";
const REQUEST_ID_PREFIX: &str = "hook";
pub const NO_MESSAGING: &str = "agent messaging is off in this session";
pub const NO_REPLY_SENDER: &str = "the consumed message names no sender to reply to";

pub type MessagingFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The session's peers as its hooks reach them. Each future owns what it needs, so it
/// runs off the actor.
pub trait Messaging: Send + Sync {
    /// [`PeerSession::send_from`].
    fn send(
        &self,
        origin: SendOrigin,
        target: String,
        text: String,
        reply_to: Option<MessageKey>,
        request_id: String,
    ) -> MessagingFuture<Result<PeerSendReceipt, SendFailure>>;
    /// [`PeerSession::settle_consumed`], which is cheap and never blocks.
    fn settle(&self, key: &MessageKey, hook: &str) -> bool;
    /// [`PeerSession::return_consumed`], which is cheap and never blocks.
    fn give_back(&self, key: &MessageKey) -> bool;
    /// [`PeerSession::offer_waiting`], for an observer installed before the runtime armed what
    /// it watches.
    fn offer_again(&self);
    /// [`PeerSession::release_consumed`] of a delivery as a firing's row stores it.
    fn release(&self, delivery: &str) -> MessagingFuture<Result<(), ReleaseError>>;
    /// [`PeerSession::history_version`].
    fn history_version(&self) -> MessagingFuture<Result<HistoryVersion, String>>;
    /// [`PeerSession::work_cursor`].
    fn work_cursor(&self) -> MessagingFuture<Result<WorkCursor, String>>;
    /// [`PeerSession::published_work_since`].
    fn published_work_since(
        &self,
        after: WorkCursor,
        limit: usize,
    ) -> MessagingFuture<Result<Vec<(WorkCursor, WorkItem)>, String>>;
}

#[derive(Debug, Error)]
pub enum ReleaseError {
    /// Another build wrote it, or it is damaged: no release can read it.
    #[error("the stored delivery no longer reads as a message: {0}")]
    Unreadable(String),
    /// The session closed, so a later one takes it back.
    #[error("{0}")]
    Refused(String),
}

/// What the observers match against: the armed hooks with a `message_received` or
/// `commission_finished` trigger in name order and the pause latch, which the actor publishes,
/// and whether a session is attached, which the handle sets before the actor learns of it, so
/// the replay of an observer installed right after may take messages. A consuming trigger takes
/// one only while a session is attached and the latch is clear.
#[derive(Default)]
pub(super) struct Watching {
    pub(super) attached: bool,
    pub(super) paused: bool,
    pub(super) armed: Vec<(String, Arc<HookEntry>)>,
}

/// Turns the messages a session receives into events for the hooks they match.
pub(super) struct Observer {
    pub(super) watching: Arc<ArcSwap<Watching>>,
    pub(super) commands: flume::Sender<Command>,
}

/// A message the session offered, with the hooks whose triggers it matched.
pub(super) struct Observed {
    pub(super) key: MessageKey,
    /// The key with the admission, so a message fires each trigger once as it is held and once
    /// as it is queued.
    pub(super) event_key: String,
    /// As a hook that did not take it sees it.
    pub(super) detail: MessageDetail,
    /// In name order.
    pub(super) matches: Vec<Matched>,
}

/// A hook a message matched, with the index of the trigger that matched it and, when
/// the hook took the message from the model, the delivery that releases it.
pub(super) struct Matched {
    pub(super) hook: String,
    pub(super) index: usize,
    pub(super) taken: Option<String>,
}

/// A `reply` the actor admitted, which goes out as its hook off the actor.
pub(super) struct Outgoing {
    origin: SendOrigin,
    request_id: String,
    text: String,
    target: String,
    reply_to: MessageKey,
}

impl Messaging for PeerSession {
    fn send(
        &self,
        origin: SendOrigin,
        target: String,
        text: String,
        reply_to: Option<MessageKey>,
        request_id: String,
    ) -> MessagingFuture<Result<PeerSendReceipt, SendFailure>> {
        let session = self.clone();
        Box::pin(async move {
            session
                .send_from(
                    &origin,
                    &target,
                    &text,
                    reply_to.as_ref(),
                    RequestIdentity::Key(request_id),
                )
                .await
        })
    }

    fn settle(&self, key: &MessageKey, hook: &str) -> bool {
        self.settle_consumed(key, hook)
    }

    fn give_back(&self, key: &MessageKey) -> bool {
        self.return_consumed(key)
    }

    fn offer_again(&self) {
        self.offer_waiting();
    }

    fn release(&self, delivery: &str) -> MessagingFuture<Result<(), ReleaseError>> {
        let stored = serde_json::from_str::<StoredDelivery>(delivery);
        let session = self.clone();
        Box::pin(async move {
            let stored = stored.map_err(|error| ReleaseError::Unreadable(error.to_string()))?;
            session
                .release_consumed(&stored)
                .await
                .map_err(ReleaseError::Refused)
        })
    }

    fn history_version(&self) -> MessagingFuture<Result<HistoryVersion, String>> {
        let session = self.clone();
        Box::pin(async move { session.history_version().await })
    }

    fn work_cursor(&self) -> MessagingFuture<Result<WorkCursor, String>> {
        let session = self.clone();
        Box::pin(async move { session.work_cursor().await })
    }

    fn published_work_since(
        &self,
        after: WorkCursor,
        limit: usize,
    ) -> MessagingFuture<Result<Vec<(WorkCursor, WorkItem)>, String>> {
        let session = self.clone();
        Box::pin(async move { session.published_work_since(after, limit).await })
    }
}

/// Every hook whose triggers match a message observes it. The first by name whose
/// matching trigger consumes takes it, if the message is queued and taking is allowed; the
/// session hands it over only once the actor has the event.
impl MessageObserver for Observer {
    fn observe(&self, message: &ObservedMessage) -> Option<String> {
        let watching = self.watching.load();
        if watching.armed.is_empty() {
            return None;
        }
        if let Some(finished) = &message.commission {
            self.commission_finished(&watching, finished);
        }
        let event = EventDetail::MessageReceived(message_detail(message));
        let mut takes = watching.attached && !watching.paused && !message.held;
        let mut matches = Vec::new();
        for (name, entry) in &watching.armed {
            let triggers = &entry.meta.triggers;
            let Some(index) = first_match(triggers, &event, &Topics) else {
                continue;
            };
            let taken = (takes && triggers.get(index).is_some_and(consumes))
                .then(|| serde_json::to_string(&message.delivery).ok())
                .flatten();
            takes &= taken.is_none();
            matches.push(Matched {
                hook: name.clone(),
                index,
                taken,
            });
        }
        let EventDetail::MessageReceived(detail) = event else {
            return None;
        };
        if matches.is_empty() {
            return None;
        }
        let taker = matches
            .iter()
            .find(|matched| matched.taken.is_some())
            .map(|matched| matched.hook.clone());
        let observed = Observed {
            key: message.key.clone(),
            event_key: event_key(&message.key, detail.admission),
            detail,
            matches,
        };
        let sent = self
            .commands
            .try_send(Command::Observed(Box::new(observed)))
            .is_ok();
        taker.filter(|_| sent)
    }
}

impl Observer {
    /// Hands the actor a finished commission that one of the armed triggers matches. The actor
    /// fires each commission's ending once, however often its outcome mail is offered.
    fn commission_finished(&self, watching: &Watching, finished: &FinishedCommission) {
        let detail = EventDetail::CommissionFinished(commission_detail(finished));
        let matched = watching
            .armed
            .iter()
            .any(|(_, entry)| first_match(&entry.meta.triggers, &detail, &Topics).is_some());
        let EventDetail::CommissionFinished(detail) = detail else {
            return;
        };
        if matched {
            let _ = self
                .commands
                .try_send(Command::CommissionFinished(Box::new(detail)));
        }
    }
}

/// The event key a commission's ending is deduplicated by.
pub(super) fn commission_event_key(detail: &CommissionFinishedDetail) -> String {
    format!(
        "{COMMISSION_KEY_PREFIX}{EVENT_KEY_SEPARATOR}{}{EVENT_KEY_SEPARATOR}{}",
        detail.commission,
        spelled(detail.state)
    )
}

/// `finished` as the event carries it, the assignee's words untrusted and bounded.
fn commission_detail(finished: &FinishedCommission) -> CommissionFinishedDetail {
    let bounded =
        |text: &String| Untrusted::text(cap_text(text.clone(), MAX_COMMISSION_TEXT_BYTES).0);
    CommissionFinishedDetail {
        commission: finished.id.to_string(),
        assignee: finished.assignee.clone(),
        state: finished.state,
        result: finished.result.as_ref().map(bounded),
        reason: finished.reason.as_ref().map(bounded),
        evidence: finished
            .evidence
            .iter()
            .take(MAX_COMMISSION_EVIDENCE)
            .map(bounded)
            .collect(),
        chain: finished.chain.clone(),
    }
}

impl Outgoing {
    /// A reply as its hook sends it: to the sender of the consumed message `event` carries,
    /// citing it.
    pub(super) fn reply(
        text: &str,
        event: &Event,
        hook: &str,
        fire_id: &str,
        seq: u64,
    ) -> HostResult<Self> {
        let (target, reply_to) = reply_recipient(event)?;
        Ok(Self {
            origin: SendOrigin::Hook(hook.to_owned()),
            request_id: request_id(fire_id, seq),
            text: text.to_owned(),
            target,
            reply_to,
        })
    }

    /// What the trace says it went to.
    pub(super) fn target(&self) -> Option<String> {
        Some(self.target.clone())
    }

    /// Sends it through `messaging`, answering as the script reads it: a receipt, or a failure
    /// it may catch.
    pub(super) fn send(
        self,
        messaging: &dyn Messaging,
    ) -> MessagingFuture<HostResult<ActionReply>> {
        let sending = messaging.send(
            self.origin,
            self.target,
            self.text,
            Some(self.reply_to),
            self.request_id,
        );
        Box::pin(async move {
            sending
                .await
                .map(|receipt| ActionReply::Sent(send_receipt(receipt)))
                .map_err(failure)
        })
    }
}

/// The retry key of a firing's action `seq`. The hub keeps it for a day, so a firing replayed
/// after a restart sends once.
pub(super) fn request_id(fire_id: &str, seq: u64) -> String {
    format!("{REQUEST_ID_PREFIX}:{fire_id}:{seq}")
}

pub(super) fn failure_kind(kind: &SendFailureKind) -> FailureKind {
    match kind {
        SendFailureKind::Refused => FailureKind::Refused,
        SendFailureKind::RateLimited => FailureKind::RateLimited,
        SendFailureKind::Unavailable => FailureKind::Unavailable,
        SendFailureKind::UnknownRecipient => FailureKind::Unavailable,
        SendFailureKind::GroupFull => FailureKind::Refused,
        SendFailureKind::ReadOnly => FailureKind::ReadOnly,
        SendFailureKind::Invalid => FailureKind::InvalidArgument,
    }
}

fn failure(failure: SendFailure) -> HostError {
    Failure::new(failure_kind(&failure.kind), failure.reason).into()
}

/// The sender of the consumed message, with the message as the reply cites it. The engine let
/// only a session's message through, so a missing sender is a reply with no target.
fn reply_recipient(event: &Event) -> HostResult<(String, MessageKey)> {
    let EventDetail::MessageReceived(message) = &event.detail else {
        return Err(Failure::new(FailureKind::NoReplyTarget, NO_REPLY_SENDER).into());
    };
    let target = message
        .sender
        .clone()
        .filter(|sender| !sender.is_empty())
        .ok_or_else(|| {
            HostError::from(Failure::new(FailureKind::NoReplyTarget, NO_REPLY_SENDER))
        })?;
    let reply_to = message.message_id.parse::<MessageKey>().map_err(failure)?;
    Ok((target, reply_to))
}

fn consumes(trigger: &Trigger) -> bool {
    matches!(trigger, Trigger::MessageReceived(filter) if filter.consume)
}

fn event_key(key: &MessageKey, admission: Admission) -> String {
    format!("{}{EVENT_KEY_SEPARATOR}{key}", spelled(admission))
}

/// A message as the event of a hook that did not take it carries it. Its id is the
/// message key, and its thread names messages by their keys too.
fn message_detail(message: &ObservedMessage) -> MessageDetail {
    let (sender_kind, sender, sender_hook, sender_label) = match &message.sender {
        ObservedSender::Session { handle } => {
            (SenderKind::Session, Some(handle.clone()), None, None)
        }
        ObservedSender::Hook { handle, hook } => (
            SenderKind::Hook,
            Some(handle.clone()),
            Some(hook.clone()),
            None,
        ),
        ObservedSender::Script { label } => {
            (SenderKind::Script, None, None, Some(Untrusted::text(label)))
        }
    };
    let (audience, topic) = audience(&message.audience);
    MessageDetail {
        message_id: message.key.to_string(),
        audience,
        topic,
        sender_title: (sender_kind != SenderKind::Script).then(|| Untrusted::text(&message.title)),
        sender_cwd: message
            .cwd
            .as_ref()
            .map(|cwd| Untrusted::text(cwd.to_string_lossy())),
        sender_kind,
        sender,
        sender_hook,
        sender_label,
        text: Untrusted::text(&message.text),
        reply_to: message.reply_to.clone(),
        thread: message.thread.as_ref().map(|thread| MessageThread {
            root: thread.root.to_string(),
            parent: thread.parent.to_string(),
        }),
        admission: if message.held {
            Admission::Held
        } else {
            Admission::Queued
        },
        delivery: if message.catch_up {
            Delivery::CatchUp
        } else {
            Delivery::Live
        },
        consumed: false,
    }
}

fn audience(audience: &PeerAudience) -> (Audience, Option<String>) {
    match audience {
        PeerAudience::Direct => (Audience::Direct, None),
        PeerAudience::Topic { topic } => (Audience::Topic, Some(topic.clone())),
        PeerAudience::Broadcast => (Audience::Broadcast, None),
    }
}

/// A recipient that consumed the message took it as it would have queued it.
fn send_receipt(receipt: PeerSendReceipt) -> SendReceipt {
    let status = match receipt.status.as_str() {
        STATUS_QUEUED | STATUS_CONSUMED => SendStatus::Queued,
        STATUS_HELD => SendStatus::Held,
        _ => SendStatus::Unknown,
    };
    SendReceipt {
        status,
        message_id: receipt.message_id,
        reason: receipt.reason,
    }
}
