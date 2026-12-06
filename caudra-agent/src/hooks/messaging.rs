//! Hooks in agent messaging. The runtime reads the work the session published through a
//! [`Messaging`], which [`PeerSession`] implements, while the session's [`Observer`] turns each message the session receives into
//! `message_received` events, and the hub's outcome mail into `commission_finished` ones. The
//! observer runs under the session's state lock: it reads the snapshot of armed triggers the
//! actor last published, never blocks, and only `try_send`s to the actor.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use arc_swap::ArcSwap;
use caudra_hooks::event::{
    Admission, Audience, CommissionFinishedDetail, Delivery, EventDetail, MAX_COMMISSION_EVIDENCE,
    MAX_COMMISSION_TEXT_BYTES, MessageDetail, MessageThread, SenderKind, cap_text,
};
use caudra_hooks::matcher::first_match;
use caudra_hooks::untrusted::Untrusted;
use caudra_providers::PeerAudience;

use super::entry::HookEntry;
use super::handle::Command;
use super::manager::{Topics, spelled};
use crate::peers::{
    FinishedCommission, HistoryVersion, MessageKey, MessageObserver, ObservedMessage,
    ObservedSender, PeerSession, WorkCursor, WorkItem,
};

const EVENT_KEY_SEPARATOR: char = ':';
const COMMISSION_KEY_PREFIX: &str = "commission";

pub type MessagingFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The session's peers as its hooks reach them. Each future owns what it needs, so it
/// runs off the actor.
pub trait Messaging: Send + Sync {
    /// [`PeerSession::offer_waiting`], for an observer installed before the runtime armed what
    /// it watches.
    fn offer_again(&self);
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

/// What the observers match against: the armed hooks with a `message_received` or
/// `commission_finished` trigger in name order, which the actor publishes.
#[derive(Default)]
pub(super) struct Watching {
    pub(super) armed: Vec<(String, Arc<HookEntry>)>,
}

/// Turns the messages a session receives into events for the hooks they match.
pub(super) struct Observer {
    pub(super) watching: Arc<ArcSwap<Watching>>,
    pub(super) commands: flume::Sender<Command>,
}

/// A message the session offered, with the hooks whose triggers it matched.
pub(super) struct Observed {
    /// The key with the admission, so a message fires each trigger once as it is held and once
    /// as it is queued.
    pub(super) event_key: String,
    pub(super) detail: MessageDetail,
    /// In name order.
    pub(super) matches: Vec<Matched>,
}

/// A hook a message matched, with the index of the trigger that matched it.
pub(super) struct Matched {
    pub(super) hook: String,
    pub(super) index: usize,
}

impl Messaging for PeerSession {
    fn offer_again(&self) {
        self.offer_waiting();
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

/// Every hook whose triggers match a message observes it. A hook never takes the message from
/// the model.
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
        let matches: Vec<_> = watching
            .armed
            .iter()
            .filter_map(|(name, entry)| {
                first_match(&entry.meta.triggers, &event, &Topics).map(|index| Matched {
                    hook: name.clone(),
                    index,
                })
            })
            .collect();
        let EventDetail::MessageReceived(detail) = event else {
            return None;
        };
        if !matches.is_empty() {
            let observed = Observed {
                event_key: event_key(&message.key, detail.admission),
                detail,
                matches,
            };
            let _ = self
                .commands
                .try_send(Command::Observed(Box::new(observed)));
        }
        None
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

fn event_key(key: &MessageKey, admission: Admission) -> String {
    format!("{}{EVENT_KEY_SEPARATOR}{key}", spelled(admission))
}

/// A message as its event carries it. Its id is the message key, and its thread names messages
/// by their keys too.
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
    }
}

fn audience(audience: &PeerAudience) -> (Audience, Option<String>) {
    match audience {
        PeerAudience::Direct => (Audience::Direct, None),
        PeerAudience::Topic { topic } => (Audience::Topic, Some(topic.clone())),
        PeerAudience::Broadcast => (Audience::Broadcast, None),
    }
}
