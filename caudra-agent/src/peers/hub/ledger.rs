//! The hub's side of the history and consumer groups every node shares: it
//! runs each node's [`WorkOp`]s, [`HistoryRead`]s, [`HistoryNote`]s and
//! publications on its own history, the one writer, and records the direct
//! mail it routes.

use std::sync::Arc;

use caudra_providers::PeerAudience;
use caudra_storage::agents::Resolution;
use caudra_storage::chains::ChainStamp;
use caudra_storage::id::AgentId;
use caudra_storage::messages::{
    DeliveryRecord, Freeze, HistoryChannel, MessageLog, MessageLogError, MessageRecipient,
    MessageRef, MessageThread, NewMessage, OWNER_SESSION, PENDING, PRINCIPAL_NODE_SEPARATOR,
    WorkFence, WorkFilter, WorkRefusal, Worker,
};
use futures_lite::future;
use serde::{Deserialize, Serialize};

use super::super::ledger::{
    ChannelRead, HistoryAnswer, HistoryNote, HistoryRead, LedgerFailure, PublishRefusal,
    PublishRefusalKind, WorkAnswer, WorkClaim, WorkOp,
};
use super::super::mail::{Answered, MailError, MailFrame};
use super::super::topics::pattern_matches;
use super::super::work::{parked_by_screening, tally};
use super::super::{
    AGENT_SEPARATOR, Delivery, HANDLE_PREFIX, INVALID_TARGET, NO_THREAD, NOT_RECORDED, PeerInfo,
    PublishReceipt, RecipientReceipt, Route, STALE_TARGET, STATUS_CONSUMED, STATUS_DELIVERED,
    STATUS_DROPPED, STATUS_HELD, STATUS_QUEUED, STATUS_RATE_LIMITED, STATUS_REFUSED,
    STATUS_REJECTED, STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendReceipt, THREAD_FULL,
    THREAD_TOPIC_MISMATCH, ThreadStamp, UNKNOWN_THREAD, WorkAction, audience_members,
    check_publication, forget_shared_handles, handle_address, lock, parse_handle_address,
    recipient_room, subscribed,
};
use super::command::{HubHistory, NO_HUB_HISTORY, rows};
use super::owner::{OwnerParticipant, owner_target};
use super::requests::{
    self, AGENT_PRINCIPAL, Admitted, Earlier, KeyRefusal, KeyedRequest, Plan, REQUEST_IN_FLIGHT,
    SESSION_PRINCIPAL, Settled,
};
use super::{
    Admission, HUB_FULL, HUB_STORE, MailConnection, MailRouter, MailStore, MailTask, NOT_ATTESTED,
    QUEUED_AT_HUB, QueueRefusal, Router, RouterOptions, RouterState, Subscriber, root,
};

/// What a session may report became of a message it received.
const NOTED_STATUSES: [&str; 6] = [
    STATUS_QUEUED,
    STATUS_HELD,
    STATUS_DELIVERED,
    STATUS_REJECTED,
    STATUS_CONSUMED,
    STATUS_DROPPED,
];
pub(super) const TOPIC_ARCHIVED: &str = "topic_archived";
pub(super) const TOPIC_CONFLICT: &str = "topic_conflict";

/// The status a recipient's delivery settled with, and why.
pub(super) type Outcome = (String, Option<String>);

/// One destination of a message, and the session the history keys its
/// outcome by.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Destination {
    /// A route, an `@alias`, or `@alias#agt_...` for a persistent agent's
    /// queue.
    pub(super) target: String,
    pub(super) session: String,
    pub(super) title: String,
    pub(super) handle: Option<String>,
    /// An owner-confirmed live route must still belong to this node at forward time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) node: Option<String>,
}

/// Where a thread reply sits, and the session the history keys the copy
/// for its root's author by, when one takes it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct ThreadPlace {
    pub(super) thread: MessageThread,
    pub(super) author: Option<String>,
}

/// Where the author of a thread's root takes a reply in it, and the
/// persistent agent it is, if any.
pub(super) struct RootAuthor {
    destination: Destination,
    agent: Option<AgentId>,
}

/// Who publishes: a session of the linked instance `Session` names, which
/// the hub attests, or a sender outside every session whose retry keys
/// belong to `principal`.
pub(super) enum Publisher {
    Session(u64),
    External { principal: String },
}

impl Destination {
    pub(super) fn live(peer: PeerInfo) -> Self {
        Self {
            session: peer.session_id.to_string(),
            target: peer.target,
            title: peer.name,
            handle: peer.handle,
            node: None,
        }
    }

    pub(super) fn durable_target(alias: &str, agent: AgentId) -> String {
        format!("{}#{agent}", handle_address(alias))
    }

    pub(super) fn durable(subscriber: Subscriber) -> Self {
        let target = Self::durable_target(&subscriber.alias, subscriber.agent);
        Self {
            session: target.clone(),
            target,
            title: subscriber.alias.clone(),
            handle: Some(subscriber.alias),
            node: None,
        }
    }

    pub(super) fn recipient(&self) -> MessageRecipient {
        MessageRecipient {
            session: self.session.clone(),
            name: Some(self.title.clone()),
            handle: self.handle.clone(),
        }
    }

    pub(super) fn receipt(&self, status: String, reason: Option<String>) -> RecipientReceipt {
        RecipientReceipt {
            target: self.target.clone(),
            title: self.title.clone(),
            handle: self.handle.clone(),
            status,
            reason,
        }
    }
}

impl HubHistory {
    pub(super) async fn record_direct(
        &self,
        entry: NewMessage,
        recipient: MessageRecipient,
        node: Option<String>,
    ) -> Result<i64, String> {
        self.history
            .query(move |log| {
                log.record_routed_fan_out(
                    &entry,
                    None,
                    [(&recipient, node.as_deref())],
                    usize::MAX,
                    0,
                    None,
                    None,
                )
                .map(|recorded| recorded.seq)
            })
            .await
    }

    /// Runs `op` for the session `route` names. It is queued before this
    /// returns, behind everything queued earlier.
    fn work(
        &self,
        now_ms: u64,
        route: Route,
        op: WorkOp,
    ) -> impl Future<Output = Result<WorkAnswer, LedgerFailure>> + Send + 'static {
        let decided = self
            .history
            .decided(move |log| run_work(log, now_ms, &route, op));
        async move { answered(decided.await) }
    }

    fn recall(
        &self,
        session: String,
        read: HistoryRead,
    ) -> impl Future<Output = Result<HistoryAnswer, LedgerFailure>> + Send + 'static {
        let decided = self
            .history
            .decided(move |log| run_read(log, &session, read));
        async move { answered(decided.await) }
    }

    /// Records `note` for `session`, or for `durable`, the queue of the
    /// persistent agent the session runs as, when the message went there.
    fn note(
        &self,
        session: String,
        node: String,
        durable: Option<String>,
        owner: Option<OwnerParticipant>,
        note: HistoryNote,
        now_ms: u64,
    ) {
        self.history.report(move |log| match note {
            HistoryNote::Reached {
                sender_route,
                message_id,
                name,
                handle,
                status,
                reason,
            } => {
                let queued = if let Some(owner) = owner {
                    // History notes normally upsert a row (e.g. catch-up).
                    // Never let one manufacture an owner reply capability.
                    let Some(session) = owner.recipient(log, &sender_route, &message_id, false)?
                    else {
                        return Ok(());
                    };
                    Some(session)
                } else {
                    match (durable, log.recorded(&sender_route, &message_id)?) {
                        (Some(durable), Some(seq)) => log
                            .deliveries(&[seq])?
                            .into_iter()
                            .any(|delivery| delivery.recipient_session == durable)
                            .then_some(durable),
                        _ => None,
                    }
                };
                log.transition_on_node(
                    &sender_route,
                    &message_id,
                    &MessageRecipient {
                        session: queued.unwrap_or(session),
                        name: Some(name),
                        handle,
                    },
                    Some(&node),
                    &status,
                    reason.as_deref(),
                    now_ms,
                )
            }
            HistoryNote::Seen {
                sender_route,
                message_id,
            } => log.mark_seen(&session, &sender_route, &message_id),
        });
    }
}

fn answered<T>(decided: Result<Result<T, WorkRefusal>, String>) -> Result<T, LedgerFailure> {
    match decided {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(refusal)) => Err(LedgerFailure::Refused {
            reason: refusal.to_string(),
        }),
        Err(reason) => Err(LedgerFailure::Failed { reason }),
    }
}

fn run_work(
    log: &mut MessageLog,
    now_ms: u64,
    route: &Route,
    op: WorkOp,
) -> Result<WorkAnswer, MessageLogError> {
    let session = route.session.to_string();
    Ok(match op {
        WorkOp::Check { groups } => {
            for group in &groups {
                log.group(group)?;
            }
            WorkAnswer::Done
        }
        WorkOp::Groups => WorkAnswer::Groups {
            groups: log.groups()?,
        },
        WorkOp::Claim {
            name,
            handle,
            groups,
            admission,
        } => {
            let worker = Worker {
                session,
                route: route.target(),
                name: Some(name),
                handle,
            };
            let claimed = log.claim_work(&worker, &groups, now_ms, |item| {
                admission.admits(item, route)
            })?;
            let claim =
                match claimed {
                    Some(assignment) => {
                        let released = log.work_detail(&assignment.work.name)?.attempts.iter().any(
                            |attempt| attempt.detail.as_deref().is_some_and(parked_by_screening),
                        );
                        Some(Box::new(WorkClaim {
                            item: assignment.work,
                            token: assignment.token,
                            released,
                        }))
                    }
                    None => None,
                };
            WorkAnswer::Claimed { claim }
        }
        WorkOp::Release { work, token } => {
            log.release_work(&work, &token, now_ms)?;
            WorkAnswer::Done
        }
        WorkOp::Renew { work, token } => WorkAnswer::Renewed {
            until_ms: log.renew_work(&work, &token, now_ms)?,
        },
        WorkOp::Finish {
            work,
            token,
            outcome,
        } => {
            let fence = token.map_or(WorkFence::Owner(session), WorkFence::Lease);
            WorkAnswer::Item {
                item: Box::new(log.finish_work(&work, &fence, &outcome, now_ms)?),
            }
        }
        WorkOp::Pause {
            work,
            token,
            stopped,
            reason,
        } => WorkAnswer::Paused {
            state: log.pause_work(&work, &token, stopped, &reason, now_ms)?,
        },
        WorkOp::Owned { states, limit } => {
            let filter = WorkFilter {
                owner: Some(session),
                states,
                ..WorkFilter::default()
            };
            WorkAnswer::Items {
                items: log.work(&filter, None, rows(limit))?,
                cut: false,
            }
        }
        WorkOp::Skipped { groups, admission } => {
            let mut skipped = Vec::new();
            log.for_each_pending(&groups, &session, |item| {
                if let Some(hold) = admission.passes_over(&item, route) {
                    skipped.push((item.group, hold));
                }
            })?;
            WorkAnswer::Skipped {
                skipped: tally(skipped),
            }
        }
        WorkOp::Cursor => WorkAnswer::Cursor {
            changed: log.last_work_change()?,
        },
        WorkOp::Published { after, limit } => {
            let filter = WorkFilter {
                publisher: Some(session),
                ..WorkFilter::default()
            };
            WorkAnswer::Items {
                items: log.work_changed_after(&filter, after, rows(limit))?,
                cut: false,
            }
        }
        WorkOp::Manage { work, action } => {
            let (item, repeats_claims) = match action {
                WorkAction::Retry => {
                    let claimed = !log.work_detail(&work)?.attempts.is_empty();
                    (log.retry_work(&work, now_ms)?, claimed)
                }
                WorkAction::Pause => (log.hold_work(&work, now_ms)?, false),
                WorkAction::Cancel => (log.cancel_work(&work, now_ms)?, false),
            };
            WorkAnswer::Managed {
                item: Box::new(item),
                repeats_claims,
            }
        }
        #[cfg(debug_assertions)]
        WorkOp::Item { work } => WorkAnswer::Item {
            item: Box::new(log.work_item(&work)?),
        },
    })
}

fn run_read(
    log: &mut MessageLog,
    session: &str,
    read: HistoryRead,
) -> Result<HistoryAnswer, MessageLogError> {
    Ok(match read {
        HistoryRead::Unseen { patterns, limit } => HistoryAnswer::Messages {
            messages: log.unseen(
                session,
                |topic| {
                    patterns
                        .iter()
                        .any(|pattern| pattern_matches(pattern, topic))
                },
                rows(limit),
            )?,
            cut: false,
        },
        HistoryRead::Directory => HistoryAnswer::Directory {
            topics: log.directory()?,
        },
        HistoryRead::Topics {
            pattern,
            before,
            limit,
        } => {
            let channel = match pattern {
                Some(pattern) => HistoryChannel::Topics(
                    log.directory()?
                        .into_iter()
                        .map(|summary| summary.topic)
                        .filter(|topic| pattern_matches(&pattern, topic))
                        .collect(),
                ),
                None => HistoryChannel::Broadcast,
            };
            HistoryAnswer::Messages {
                messages: log.history(&channel, before, rows(limit))?,
                cut: false,
            }
        }
        HistoryRead::Channels => HistoryAnswer::Channels {
            channels: log.channels(session)?,
        },
        HistoryRead::Page {
            channel,
            before,
            limit,
        } => {
            let (channel, thread_topic) = match channel {
                ChannelRead::Topic { topic } => (HistoryChannel::Topics(vec![topic]), None),
                ChannelRead::Broadcast => (HistoryChannel::Broadcast, None),
                ChannelRead::Direct { peer } => (
                    HistoryChannel::Direct {
                        session: session.to_owned(),
                        peer,
                    },
                    None,
                ),
                ChannelRead::Thread { topic, root } => (HistoryChannel::Thread(root), Some(topic)),
            };
            let mut messages = log.history(&channel, before, rows(limit))?;
            if let Some(topic) = thread_topic {
                messages.retain(|message| message.message.audience.topic() == Some(topic.as_str()));
            }
            let seqs: Vec<i64> = messages.iter().map(|message| message.seq).collect();
            HistoryAnswer::Page {
                deliveries: log.deliveries(&seqs)?,
                messages,
                cut: false,
            }
        }
        HistoryRead::Thread {
            sender_route,
            message_id,
            before,
            limit,
        } => {
            let root = log
                .thread_of(&sender_route, &message_id)?
                .map(|position| position.root)
                .filter(|root| root.message.audience.topic().is_some());
            let messages = match &root {
                Some(root) => {
                    log.history(&HistoryChannel::Thread(root.seq), before, rows(limit))?
                }
                None => Vec::new(),
            };
            HistoryAnswer::Thread {
                root: root.map(Box::new),
                messages,
                cut: false,
            }
        }
        HistoryRead::Version => HistoryAnswer::Version {
            version: log.version()?,
        },
    })
}

impl<S> RouterState<S> {
    /// The session `route` names, once the host token `endpoint` said hello
    /// with shows it is one of that instance's.
    pub(super) fn attested_route(
        &self,
        endpoint: u64,
        route: &str,
    ) -> Result<Route, LedgerFailure> {
        let refused = |reason: &str| LedgerFailure::Refused {
            reason: reason.into(),
        };
        let route = Route::parse(route).map_err(|_| refused(INVALID_TARGET))?;
        let host = self
            .endpoints
            .get(&endpoint)
            .and_then(|endpoint| endpoint.host.as_deref());
        (host == Some(route.host.as_str()))
            .then_some(route)
            .ok_or_else(|| refused(NOT_ATTESTED))
    }
}

impl<S: MailStore> RouterState<S> {
    /// The queue a publication reaches the persistent agent at that the
    /// session `route` names runs as, while it holds the agent's alias.
    fn durable_queue(&self, endpoint: u64, route: &Route) -> Option<String> {
        let peer = self
            .endpoints
            .get(&endpoint)?
            .roster
            .iter()
            .find(|peer| peer.session_id == route.session && self.owns(endpoint, peer))?;
        Some(Destination::durable_target(
            peer.handle.as_deref()?,
            peer.agent?,
        ))
    }
}

impl<S: MailStore> Router<S> {
    pub(super) fn ledger(&self) -> Result<&HubHistory, LedgerFailure> {
        self.history
            .as_ref()
            .ok_or_else(|| LedgerFailure::failed(NO_HUB_HISTORY))
    }
}

impl<S: MailStore> MailConnection<S> {
    pub(super) fn work(
        &self,
        id: u64,
        route: &str,
        mut op: WorkOp,
    ) -> Result<Option<MailTask>, MailError> {
        if matches!(
            op,
            WorkOp::Claim {
                handle: Some(_),
                ..
            }
        ) {
            self.router.refresh_detached();
        }
        let router = &self.router.0;
        let (route, outbound) = {
            let state = lock(&router.state);
            state.helloed(self.endpoint)?;
            let route = state.attested_route(self.endpoint, route);
            if let (Ok(route), WorkOp::Claim { handle, .. }) = (&route, &mut op) {
                handle.take_if(|handle| {
                    !state.owners.get(handle.as_str()).is_some_and(|owner| {
                        owner.endpoint == self.endpoint && owner.session == route.session
                    })
                });
            }
            (route, state.endpoints[&self.endpoint].outbound.clone())
        };
        let now = (router.options.clock)();
        let reviewed = matches!(
            op,
            WorkOp::Pause { .. } | WorkOp::Manage { .. } | WorkOp::Finish { .. }
        )
        .then(|| Arc::clone(router));
        let working = route.and_then(|route| Ok(router.ledger()?.work(now, route, op)));
        Ok(Some(Box::pin(async move {
            let result = match working {
                Ok(working) => working.await,
                Err(failure) => Err(failure),
            };
            if let (Ok(_), Some(router)) = (&result, reviewed) {
                router.inbox_changed();
            }
            let result = result.map(|mut answer| {
                answer.fit(id);
                Box::new(answer)
            });
            let _ = outbound.send_async(MailFrame::Worked { id, result }).await;
        })))
    }

    pub(super) fn recall(
        &self,
        id: u64,
        route: &str,
        read: HistoryRead,
    ) -> Result<Option<MailTask>, MailError> {
        let router = &self.router.0;
        let (route, outbound) = {
            let state = lock(&router.state);
            state.helloed(self.endpoint)?;
            (
                state.attested_route(self.endpoint, route),
                state.endpoints[&self.endpoint].outbound.clone(),
            )
        };
        let reading =
            route.and_then(|route| Ok(router.ledger()?.recall(route.session.to_string(), read)));
        Ok(Some(Box::pin(async move {
            let result = match reading {
                Ok(reading) => reading.await,
                Err(failure) => Err(failure),
            };
            let result = result.map(|mut answer| {
                answer.fit(id);
                Box::new(answer)
            });
            let _ = outbound
                .send_async(MailFrame::Recalled { id, result })
                .await;
        })))
    }

    pub(super) fn note(&self, route: &str, note: HistoryNote) -> Result<(), MailError> {
        let router = &self.router.0;
        let (route, durable, owner, node) = {
            let mut state = lock(&router.state);
            state.helloed(self.endpoint)?;
            let route = state.attested_route(self.endpoint, route);
            let durable = route
                .as_ref()
                .ok()
                .and_then(|route| state.durable_queue(self.endpoint, route));
            let owner = if matches!(&note, HistoryNote::Reached {sender_route, ..} if owner_target(sender_route))
            {
                let Ok(route) = &route else { return Ok(()) };
                let Some(participant) = state.owner_participant(self.endpoint, route) else {
                    return Ok(());
                };
                Some(participant)
            } else {
                None
            };
            (
                route,
                durable,
                owner,
                state.endpoints[&self.endpoint].node.id.clone(),
            )
        };
        let noted = match &note {
            HistoryNote::Reached { status, .. } => NOTED_STATUSES.contains(&status.as_str()),
            HistoryNote::Seen { .. } => true,
        };
        if let (Ok(route), Ok(ledger), true) = (route, router.ledger(), noted) {
            let session = route.session.to_string();
            ledger.note(
                session,
                node,
                durable,
                owner,
                note,
                (router.options.clock)(),
            );
        }
        Ok(())
    }

    pub(super) fn publish(
        &self,
        id: u64,
        delivery: Delivery,
        key: Option<String>,
    ) -> Result<Option<MailTask>, MailError> {
        let outbound = {
            let state = lock(&self.router.0.state);
            state.helloed(self.endpoint)?;
            state.endpoints[&self.endpoint].outbound.clone()
        };
        let (router, endpoint) = (self.router.clone(), self.endpoint);
        Ok(Some(Box::pin(async move {
            let (result, replay) = match router
                .fan_out(delivery, Publisher::Session(endpoint), key)
                .await
            {
                Ok(answered) => (Ok(Box::new(answered.answer)), answered.replay),
                Err(refusal) => (Err(refusal), None),
            };
            let _ = outbound
                .send_async(MailFrame::Published { id, result, replay })
                .await;
        })))
    }

    /// Records a send of this instance in the hub's history before routing
    /// it, so nothing goes out unrecorded. The record blocks this channel's
    /// frames, which keeps its sends in order.
    pub(super) fn send_recorded(
        &self,
        id: u64,
        target: String,
        mut delivery: Delivery,
    ) -> Result<MailTask, MailError> {
        if target == OWNER_SESSION || owner_target(&target) {
            return self.reply_owner(id, target, delivery, None);
        }
        let router = &self.router.0;
        let now = (router.options.clock)();
        let (placed, outbound, node) = {
            let mut state = lock(&router.state);
            state.helloed(self.endpoint)?;
            let placed = state.placed(self.endpoint, &target, &mut delivery, now, &router.options);
            let node = placed
                .as_ref()
                .ok()
                .and_then(|_| state.recipient_node(&target));
            (
                placed,
                state.endpoints[&self.endpoint].outbound.clone(),
                node,
            )
        };
        let message_id = delivery.message_id.clone();
        let sender_route = delivery.sender.route.target();
        let session = recipient_session(&target);
        let admission = match (placed, router.ledger()) {
            (Err(answer), _) => *answer,
            (Ok(_), Err(failure)) => Admission::Failed(SendReceipt::new(
                STATUS_UNAVAILABLE,
                &message_id,
                Some(&failure.reason()),
            )),
            (Ok(stamp), Ok(ledger)) => {
                let recipient = MessageRecipient {
                    session: session.clone(),
                    name: None,
                    handle: None,
                };
                match future::block_on(ledger.record_direct(
                    delivery.history_entry(now),
                    recipient,
                    node,
                )) {
                    Ok(_) => {
                        lock(&router.state).route(&target, delivery, stamp, now, &router.options)
                    }
                    Err(error) => Admission::Failed(SendReceipt::new(
                        STATUS_UNAVAILABLE,
                        &message_id,
                        Some(&format!("{NOT_RECORDED}: {error}")),
                    )),
                }
            }
        };
        let router = Arc::clone(router);
        Ok(Box::pin(async move {
            let recorded = matches!(admission, Admission::Forward(_) | Admission::Queued { .. });
            let receipt = Arc::clone(&router).settle(admission).await;
            if recorded && let Ok(ledger) = router.ledger() {
                ledger.history.receipt(
                    sender_route,
                    message_id,
                    session,
                    receipt.status.clone(),
                    receipt.reason.clone(),
                );
            }
            let _ = outbound
                .send_async(MailFrame::Sent {
                    id,
                    receipt,
                    replay: None,
                })
                .await;
        }))
    }

    /// [`Self::send_recorded`] under the retry `key`. A repeat of a send
    /// the hub kept answers what the first one got, sending again only to
    /// a recipient whose outcome is still unknown within its delivery
    /// window.
    pub(super) fn send_keyed(
        &self,
        id: u64,
        target: String,
        mut delivery: Delivery,
        key: String,
    ) -> Result<MailTask, MailError> {
        if target == OWNER_SESSION || owner_target(&target) {
            return self.reply_owner(id, target, delivery, Some(key));
        }
        let router = &self.router.0;
        let now = (router.options.clock)();
        let (request, outbound) = {
            let mut state = lock(&router.state);
            state.helloed(self.endpoint)?;
            let request = state.keyed(self.endpoint, &target, &mut delivery, key);
            (request, state.endpoints[&self.endpoint].outbound.clone())
        };
        let message_id = delivery.message_id.clone();
        let refused = |status: &str, reason: &str| {
            Ok(sent(
                outbound.clone(),
                id,
                SendReceipt::new(status, &message_id, Some(reason)),
            ))
        };
        let request = match request {
            Ok(request) => request,
            Err((status, reason)) => return refused(status, reason),
        };
        let ledger = match router.ledger() {
            Ok(ledger) => ledger,
            Err(failure) => return refused(STATUS_UNAVAILABLE, &failure.reason()),
        };
        let run = Arc::clone(&router.options.run);
        let reserved = future::block_on(ledger.history.query({
            let (request, run) = (request.clone(), Arc::clone(&run));
            move |log| requests::reserve(log, &request, &run, now)
        }));
        let earlier = match reserved {
            Err(error) => return refused(STATUS_UNAVAILABLE, &format!("{NOT_RECORDED}: {error}")),
            Ok(Err(refusal)) => return refused(refusal.status(), refusal.reason()),
            Ok(Ok(Admitted::Earlier(earlier))) => Some(earlier),
            Ok(Ok(Admitted::Fresh)) => None,
        };
        if let Some(earlier) = earlier {
            let router = self.router.clone();
            return Ok(Box::pin(async move {
                let earlier = router.resend(&request, *earlier).await;
                let _ = outbound
                    .send_async(MailFrame::Sent {
                        id,
                        receipt: earlier.send_receipt(),
                        replay: Some(earlier.sender_route()),
                    })
                    .await;
            }));
        }
        let placed = {
            let mut state = lock(&router.state);
            state
                .placed(self.endpoint, &target, &mut delivery, now, &router.options)
                .map(|stamp| {
                    (
                        stamp,
                        state.qualified(&target),
                        state.recipient_node(&target),
                    )
                })
        };
        let (stamp, frozen, node) = match placed {
            Ok(placed) => placed,
            Err(answer) => {
                ledger
                    .history
                    .report(move |log| requests::abandon(log, &request));
                return Ok(Arc::clone(router).answer(id, *answer, outbound));
            }
        };
        let session = recipient_session(&target);
        let plan = Plan {
            issued_ms: now,
            stamp: stamp.clone(),
            delivery: delivery.clone(),
            destinations: vec![Destination {
                target: frozen,
                session: session.clone(),
                title: String::new(),
                handle: None,
                node: None,
            }],
            skipped: 0,
            author: None,
        };
        let sender_route = delivery.sender.route.target();
        let recipient = MessageRecipient {
            session: session.clone(),
            name: None,
            handle: None,
        };
        let recorded = future::block_on(ledger.history.query({
            let (request, run) = (request.clone(), Arc::clone(&run));
            let entry = delivery.history_entry(now);
            move |log| {
                requests::record_frozen(log, &request, &run, &entry, &plan, |log, freeze| {
                    log.record_routed_fan_out(
                        &entry,
                        None,
                        [(&recipient, node.as_deref())],
                        usize::MAX,
                        0,
                        Some(freeze),
                        None,
                    )
                })
            }
        }));
        match recorded {
            Ok(Ok(_)) => {}
            Ok(Err(refusal)) => return refused(refusal.status(), refusal.reason()),
            Err(error) => {
                return refused(STATUS_UNAVAILABLE, &format!("{NOT_RECORDED}: {error}"));
            }
        }
        let admission = lock(&router.state).route(&target, delivery, stamp, now, &router.options);
        let router = Arc::clone(router);
        Ok(Box::pin(async move {
            let recorded = matches!(admission, Admission::Forward(_) | Admission::Queued { .. });
            let receipt = Arc::clone(&router).settle(admission).await;
            if let Ok(ledger) = router.ledger() {
                if recorded {
                    ledger.history.receipt(
                        sender_route,
                        message_id,
                        session,
                        receipt.status.clone(),
                        receipt.reason.clone(),
                    );
                }
                let settled = Settled {
                    run: Some(run.to_string()),
                    outcomes: vec![(receipt.status.clone(), receipt.reason.clone())],
                    queued: Vec::new(),
                };
                ledger
                    .history
                    .report(move |log| requests::settle(log, &request, settled));
            }
            let _ = outbound
                .send_async(MailFrame::Sent {
                    id,
                    receipt,
                    replay: None,
                })
                .await;
        }))
    }
}

/// Answers the send `id` with `receipt`.
pub(super) fn sent(outbound: flume::Sender<MailFrame>, id: u64, receipt: SendReceipt) -> MailTask {
    Box::pin(async move {
        let _ = outbound
            .send_async(MailFrame::Sent {
                id,
                receipt,
                replay: None,
            })
            .await;
    })
}

/// The session a direct message to `target` is recorded for: the route's,
/// or the messaging name itself.
fn recipient_session(target: &str) -> String {
    if target.starts_with(HANDLE_PREFIX) {
        return target.to_owned();
    }
    Route::parse(target).map_or_else(|_| target.to_owned(), |route| route.session.to_string())
}

/// Why a publication could not be recorded.
fn unrecorded(error: &str) -> PublishRefusal {
    PublishRefusal::new(
        PublishRefusalKind::Unavailable,
        format!("{NOT_RECORDED}: {error}"),
    )
}

/// The refusal of a publication whose sender the hub refused with `status`.
fn refusal_kind(status: &str) -> PublishRefusalKind {
    match status {
        STATUS_RATE_LIMITED => PublishRefusalKind::RateLimited,
        STATUS_UNAVAILABLE => PublishRefusalKind::Unavailable,
        _ => PublishRefusalKind::Refused,
    }
}

fn key_refusal(refusal: KeyRefusal) -> PublishRefusal {
    PublishRefusal::new(refusal_kind(refusal.status()), refusal.reason())
}

/// Each recipient's outcome, in order.
pub(super) fn outcomes(receipts: &[RecipientReceipt]) -> Vec<Outcome> {
    receipts
        .iter()
        .map(|receipt| (receipt.status.clone(), receipt.reason.clone()))
        .collect()
}

impl<S: MailStore> RouterState<S> {
    /// Attests the sender of `delivery` from `publisher`, counting it
    /// against its rates, and places it in its chain.
    fn published(
        &mut self,
        publisher: &Publisher,
        delivery: &mut Delivery,
        now: u64,
        options: &RouterOptions,
    ) -> Result<(ChainStamp, Option<PeerInfo>), PublishRefusal> {
        let Publisher::Session(endpoint) = publisher else {
            return Ok((root(delivery), None));
        };
        let sender = self
            .attest(*endpoint, delivery, now, options)
            .map_err(|(status, reason)| PublishRefusal::new(refusal_kind(status), reason))?;
        let stamp = self
            .place(*endpoint, &sender, delivery)
            .map_err(QueueRefusal::publish_refusal)?;
        Ok((stamp, Some(sender)))
    }

    /// The listed sessions other than `sender`, and the persistent agents
    /// a publication may reach.
    pub(super) fn reachable(
        &mut self,
        sender: Option<&PeerInfo>,
    ) -> Result<(Vec<PeerInfo>, Vec<Subscriber>), PublishRefusal> {
        let subscribers = self.durable_subscribers()?;
        let peers = self
            .listed()
            .into_iter()
            .filter(|peer| sender.is_none_or(|sender| peer.target != sender.target))
            .collect();
        Ok((peers, subscribers))
    }

    fn durable_subscribers(&mut self) -> Result<Vec<Subscriber>, PublishRefusal> {
        self.store.subscribers().map_err(|error| {
            tracing::warn!(%error, "subscribed agents not read");
            PublishRefusal::new(PublishRefusalKind::Unavailable, HUB_STORE)
        })
    }

    /// Whom the hub attests `sender`, the session a `publisher` sends from,
    /// is: the persistent agent it runs as, else the session on its machine.
    fn principal(
        &mut self,
        publisher: &Publisher,
        sender: Option<&PeerInfo>,
    ) -> Result<Option<String>, PublishRefusal> {
        let (Publisher::Session(endpoint), Some(sender)) = (publisher, sender) else {
            return Ok(None);
        };
        self.key_principal(*endpoint, sender, None)
            .map(Some)
            .map_err(|error| {
                tracing::warn!(%error, "publisher not attested");
                PublishRefusal::new(PublishRefusalKind::Unavailable, HUB_STORE)
            })
    }

    /// Where the author of a thread's root, whom the hub attested as `root`,
    /// takes a reply in it: its persistent agent's queue, else its live
    /// session on the machine it sent from. Never the reply's own
    /// `publisher`.
    fn root_author(
        &self,
        root: Option<&str>,
        publisher: Option<&str>,
        subscribers: &[Subscriber],
    ) -> Option<RootAuthor> {
        let root = root.filter(|root| publisher != Some(*root))?;
        if let Some(agent) = root.strip_prefix(AGENT_PRINCIPAL) {
            let subscriber = subscribers
                .iter()
                .find(|subscriber| subscriber.agent.to_string() == agent)?;
            return Some(RootAuthor {
                agent: Some(subscriber.agent),
                destination: Destination::durable(subscriber.clone()),
            });
        }
        let (node, session) = root
            .strip_prefix(SESSION_PRINCIPAL)?
            .rsplit_once(PRINCIPAL_NODE_SEPARATOR)?;
        self.endpoints
            .iter()
            .filter(|(_, endpoint)| endpoint.node.id == node)
            .find_map(|(&id, endpoint)| {
                let mut peer = endpoint
                    .roster
                    .iter()
                    .find(|peer| peer.session_id.to_string() == session)?
                    .clone();
                if !self.owns(id, &peer) {
                    peer.handle = None;
                }
                Some(RootAuthor {
                    agent: peer.agent,
                    destination: Destination::live(peer),
                })
            })
    }

    /// The keyed request a session of `endpoint` makes to `destination`,
    /// once the hub attests its sender, counting nothing against its rates.
    pub(super) fn keyed(
        &mut self,
        endpoint: u64,
        destination: &str,
        delivery: &mut Delivery,
        key: String,
    ) -> Result<KeyedRequest, (&'static str, &'static str)> {
        let sender = self.identify(endpoint, delivery)?;
        let principal = self
            .key_principal(endpoint, &sender, delivery.sender.hook.as_deref())
            .map_err(|error| {
                tracing::warn!(%error, "retry key owner not read");
                (STATUS_UNAVAILABLE, HUB_STORE)
            })?;
        KeyedRequest::new(principal, key, destination, delivery)
            .map_err(|refusal| (refusal.status(), refusal.reason()))
    }

    /// Only for a newly resolved audience, under the same lock. A route is
    /// attested by its host's registration, a queue by the pinned agent.
    pub(super) fn recipient_node(&mut self, target: &str) -> Option<String> {
        if let Some(address) = target.strip_prefix(HANDLE_PREFIX) {
            let address = parse_handle_address(address).ok()?;
            let (alias, agent) = match address.split_once(AGENT_SEPARATOR) {
                Some((alias, id)) => (alias, Some(id.parse::<AgentId>().ok()?)),
                None => (address.as_str(), None),
            };
            return match self.store.resolve(alias, agent.as_ref()) {
                Ok(Resolution::Agent { agent, .. }) => Some(agent.node),
                _ => None,
            };
        }
        let route = Route::parse(target).ok()?;
        self.endpoints
            .values()
            .find(|linked| {
                linked.host.as_deref() == Some(route.host.as_str())
                    && linked.roster.iter().any(|peer| peer.target == target)
            })
            .map(|linked| linked.node.id.clone())
    }

    /// `target` naming the persistent agent an `@alias` resolves to now, so
    /// a resend reaches that agent even once the alias changes hands.
    pub(super) fn qualified(&mut self, target: &str) -> String {
        let Some(Ok(alias)) = target.strip_prefix(HANDLE_PREFIX).map(parse_handle_address) else {
            return target.to_owned();
        };
        if alias.contains(AGENT_SEPARATOR) {
            return handle_address(&alias);
        }
        match self.store.resolve(&alias, None) {
            Ok(Resolution::Agent { agent, .. }) => Destination::durable_target(&alias, agent.id),
            _ => handle_address(&alias),
        }
    }
}

impl QueueRefusal {
    fn publish_refusal(self) -> PublishRefusal {
        let (kind, reason) = match self {
            Self::Full => (PublishRefusalKind::Refused, HUB_FULL.to_owned()),
            Self::Policy(reason) => (PublishRefusalKind::Refused, reason.to_owned()),
            Self::RateLimited(reason) => (PublishRefusalKind::RateLimited, reason.to_owned()),
            Self::Budget(reason) => (PublishRefusalKind::Refused, reason),
            Self::Store(error) => {
                tracing::warn!(%error, "publication not placed");
                (PublishRefusalKind::Unavailable, HUB_STORE.to_owned())
            }
        };
        PublishRefusal::new(kind, reason)
    }
}

impl<S: MailStore> MailRouter<S> {
    /// Records `delivery`, a topic or broadcast message `publisher` sends,
    /// with the work it queues for consumer groups, and sends it to every
    /// live session it reaches and every persistent agent whose definition
    /// subscribes to it, up to the history's fan-out. Sending a recorded
    /// message again reaches the audience it first had, again only where
    /// its outcome is still unknown. Under a retry `key` the publisher used
    /// before, it answers what the first publication got instead.
    pub(super) async fn fan_out(
        &self,
        mut delivery: Delivery,
        publisher: Publisher,
        key: Option<String>,
    ) -> Result<Answered<PublishReceipt>, PublishRefusal> {
        let router = &self.0;
        let ledger = router.ledger().map_err(|failure| {
            PublishRefusal::new(PublishRefusalKind::Unavailable, failure.reason())
        })?;
        check_publication(&delivery.audience, &delivery.text)
            .map_err(|reason| PublishRefusal::new(PublishRefusalKind::Refused, reason))?;
        let Some(key) = key else {
            return self
                .publish_once(delivery, &publisher, None)
                .await
                .map(Answered::fresh);
        };
        let destination = delivery.audience.topic().unwrap_or_default().to_owned();
        let request = match &publisher {
            Publisher::Session(endpoint) => {
                self.refresh_detached();
                lock(&router.state).keyed(*endpoint, &destination, &mut delivery, key)
            }
            Publisher::External { principal } => {
                KeyedRequest::new(principal.clone(), key, &destination, &delivery)
                    .map_err(|refusal| (refusal.status(), refusal.reason()))
            }
        }
        .map_err(|(status, reason)| PublishRefusal::new(refusal_kind(status), reason))?;
        let now = (router.options.clock)();
        let admitted = ledger
            .history
            .query({
                let (request, run) = (request.clone(), Arc::clone(&router.options.run));
                move |log| requests::reserve(log, &request, &run, now)
            })
            .await
            .map_err(|error| unrecorded(&error))?
            .map_err(key_refusal)?;
        match admitted {
            Admitted::Fresh => {
                let published = self
                    .publish_once(delivery, &publisher, Some(request.clone()))
                    .await;
                if published
                    .as_ref()
                    .is_err_and(|refusal| refusal.reason != REQUEST_IN_FLIGHT)
                {
                    ledger
                        .history
                        .report(move |log| requests::abandon(log, &request));
                }
                published.map(Answered::fresh)
            }
            Admitted::Earlier(earlier) => {
                let earlier = self.resend(&request, *earlier).await;
                Ok(Answered {
                    answer: earlier.publish_receipt(),
                    replay: Some(earlier.sender_route()),
                })
            }
        }
    }

    /// One publication of `delivery`, freezing its plan for `request` when
    /// it has a retry key.
    async fn publish_once(
        &self,
        mut delivery: Delivery,
        publisher: &Publisher,
        request: Option<KeyedRequest>,
    ) -> Result<PublishReceipt, PublishRefusal> {
        let router = &self.0;
        let ledger = router.ledger().map_err(|failure| {
            PublishRefusal::new(PublishRefusalKind::Unavailable, failure.reason())
        })?;
        let thread = self.thread_reply(&mut delivery, ledger).await?;
        if request.is_none()
            && let Some(receipt) = self
                .republish(&mut delivery, publisher, ledger, thread.as_ref())
                .await?
        {
            return Ok(receipt);
        }
        let groups = match thread {
            Some(_) => 0,
            None => ledger
                .history
                .group_destinations(&delivery.audience)
                .await
                .map_err(|error| unrecorded(&error))?,
        };
        let room = recipient_room(groups, ledger.max_fanout)
            .map_err(|reason| PublishRefusal::new(PublishRefusalKind::GroupFull, reason))?;
        self.refresh_detached();
        let now = (router.options.clock)();
        let (stamp, chosen, skipped, place, principal, recipients) = {
            let mut state = lock(&router.state);
            let (stamp, sender) =
                state.published(publisher, &mut delivery, now, &router.options)?;
            let principal = state.principal(publisher, sender.as_ref())?;
            let (peers, subscribers) = state.reachable(sender.as_ref())?;
            let author = thread.as_ref().and_then(|(_, root)| {
                state.root_author(root.as_deref(), principal.as_deref(), &subscribers)
            });
            let place = thread.map(|(thread, _)| ThreadPlace {
                thread,
                author: author
                    .as_ref()
                    .map(|author| author.destination.session.clone()),
            });
            let publisher = sender.and_then(|sender| sender.agent);
            let (chosen, skipped) = audience(
                peers,
                subscribers,
                &delivery.audience,
                room,
                publisher,
                author,
            );
            let recipients = chosen
                .iter()
                .map(|destination| {
                    (
                        destination.recipient(),
                        state.recipient_node(&destination.target),
                    )
                })
                .collect::<Vec<_>>();
            (stamp, chosen, skipped, place, principal, recipients)
        };
        delivery.thread = place.as_ref().map(|place| ThreadStamp::new(&place.thread));
        let entry = delivery.history_entry((router.options.clock)());
        let max_work = ledger.max_fanout.saturating_sub(chosen.len());
        let author = place.as_ref().and_then(|place| place.author.clone());
        let plan = Plan {
            issued_ms: now,
            stamp: stamp.clone(),
            delivery: delivery.clone(),
            destinations: chosen.clone(),
            skipped,
            author: author.clone(),
        };
        let (queued, skipped, earlier) = ledger
            .history
            .decide({
                let (request, run) = (request.clone(), Arc::clone(&router.options.run));
                move |log| {
                    let record = |log: &mut MessageLog, freeze: Option<Freeze<'_>>| {
                        let earlier = log.recorded(&entry.sender.route, &entry.message_id)?;
                        let recipients = if earlier.is_some() {
                            Vec::new()
                        } else {
                            recipients
                        };
                        let recorded = match log.record_routed_fan_out(
                            &entry,
                            principal.as_deref(),
                            recipients
                                .iter()
                                .map(|(recipient, node)| (recipient, node.as_deref())),
                            max_work,
                            skipped,
                            freeze,
                            None,
                        ) {
                            Ok(recorded) => recorded,
                            Err(MessageLogError::ThreadFull) => return Ok(Err(THREAD_FULL)),
                            Err(MessageLogError::TopicArchived) => return Ok(Err(TOPIC_ARCHIVED)),
                            Err(MessageLogError::TopicConflict) => return Ok(Err(TOPIC_CONFLICT)),
                            Err(MessageLogError::UnknownThread) => return Ok(Err(UNKNOWN_THREAD)),
                            Err(error) => return Err(error),
                        };
                        let earlier = earlier.map(|seq| log.deliveries(&[seq])).transpose()?;
                        Ok(Ok((recorded.work, recorded.skipped, earlier)))
                    };
                    match &request {
                        Some(request) => requests::record_frozen(
                            log,
                            request,
                            &run,
                            &entry,
                            &plan,
                            |log, freeze| record(log, Some(freeze)),
                        ),
                        None => record(log, None).map(Ok),
                    }
                }
            })
            .await
            .map_err(|error| unrecorded(&error))?
            .map_err(|refusal| {
                let kind = match refusal {
                    WorkRefusal::BacklogFull(_)
                    | WorkRefusal::OutstandingFull
                    | WorkRefusal::GroupFanout { .. } => PublishRefusalKind::GroupFull,
                    _ => PublishRefusalKind::Unavailable,
                };
                PublishRefusal::new(kind, refusal.to_string())
            })?
            .map_err(key_refusal)?
            .map_err(|reason| PublishRefusal::new(PublishRefusalKind::Refused, reason))?;
        let (destinations, settled) = match earlier {
            None => {
                let pending = vec![None; chosen.len()];
                (chosen, pending)
            }
            Some(deliveries) => self.recover(deliveries),
        };
        let receipts = self
            .send_publication(
                &delivery,
                stamp,
                author.as_deref(),
                &destinations,
                settled,
                (router.options.clock)(),
            )
            .await;
        if let Some(request) = request {
            let settled = Settled {
                run: Some(router.options.run.to_string()),
                outcomes: outcomes(&receipts),
                queued: queued.clone(),
            };
            ledger
                .history
                .report(move |log| requests::settle(log, &request, settled));
        }
        Ok(PublishReceipt {
            message_id: delivery.message_id,
            audience: delivery.audience,
            recipients: receipts,
            skipped,
            queued,
        })
    }

    /// The thread `delivery` replies in, and whom the hub attested sent its
    /// root, once the hub checked it may: the parent is the message the
    /// sender named, the root that message's root. Clears what the sender
    /// named and set, since only the hub stamps a thread.
    async fn thread_reply(
        &self,
        delivery: &mut Delivery,
        ledger: &HubHistory,
    ) -> Result<Option<(MessageThread, Option<String>)>, PublishRefusal> {
        delivery.thread = None;
        let sender_route = delivery.reply_sender.take();
        let Some(message_id) = delivery.reply_to.take() else {
            return Ok(None);
        };
        let refused = |reason: &str| PublishRefusal::new(PublishRefusalKind::Refused, reason);
        let sender_route = sender_route.ok_or_else(|| refused(UNKNOWN_THREAD))?;
        let position = ledger
            .history
            .query({
                let (sender_route, message_id) = (sender_route.clone(), message_id.clone());
                move |log| log.thread_of(&sender_route, &message_id)
            })
            .await
            .map_err(|error| unrecorded(&error))?
            .ok_or_else(|| refused(UNKNOWN_THREAD))?;
        let Some(topic) = position.audience.topic() else {
            return Err(refused(NO_THREAD));
        };
        if delivery.audience.topic() != Some(topic) {
            return Err(refused(THREAD_TOPIC_MISMATCH));
        }
        let root = position.root;
        let thread = MessageThread {
            root: MessageRef {
                seq: root.seq,
                sender_route: root.message.sender.route.clone(),
                message_id: root.message.message_id,
            },
            parent: MessageRef {
                seq: position.seq,
                sender_route,
                message_id,
            },
        };
        Ok(Some((thread, position.root_principal)))
    }

    /// Sends a publication the history recorded already to the audience it
    /// first had, again only where its outcome is still unknown, with the
    /// work it first queued. `None` when nothing recorded it yet.
    async fn republish(
        &self,
        delivery: &mut Delivery,
        publisher: &Publisher,
        ledger: &HubHistory,
        thread: Option<&(MessageThread, Option<String>)>,
    ) -> Result<Option<PublishReceipt>, PublishRefusal> {
        let router = &self.0;
        let (sender_route, message_id) =
            (delivery.sender.route.target(), delivery.message_id.clone());
        let recorded = ledger
            .history
            .query(move |log| {
                let Some(seq) = log.recorded(&sender_route, &message_id)? else {
                    return Ok(None);
                };
                Ok(Some((
                    log.deliveries(&[seq])?,
                    log.queued_work(seq)?,
                    log.skipped(seq)?,
                )))
            })
            .await
            .map_err(|error| unrecorded(&error))?;
        let Some((deliveries, queued, skipped)) = recorded else {
            return Ok(None);
        };
        let now = (router.options.clock)();
        let (stamp, author) = {
            let mut state = lock(&router.state);
            let (stamp, sender) = state.published(publisher, delivery, now, &router.options)?;
            let author = match thread {
                Some((_, root)) => {
                    let principal = state.principal(publisher, sender.as_ref())?;
                    let subscribers = state.durable_subscribers()?;
                    state.root_author(root.as_deref(), principal.as_deref(), &subscribers)
                }
                None => None,
            };
            (stamp, author.map(|author| author.destination.session))
        };
        delivery.thread = thread.map(|(thread, _)| ThreadStamp::new(thread));
        let (destinations, settled) = self.recover(deliveries);
        let recipients = self
            .send_publication(
                delivery,
                stamp,
                author.as_deref(),
                &destinations,
                settled,
                now,
            )
            .await;
        Ok(Some(PublishReceipt {
            message_id: delivery.message_id.clone(),
            audience: delivery.audience.clone(),
            recipients,
            skipped,
            queued,
        }))
    }

    /// `earlier`, having sent the delivery its first attempt froze again,
    /// exactly, to each recipient whose outcome its run does not know yet
    /// within the delivery window. Nothing else goes out.
    pub(super) async fn resend(&self, request: &KeyedRequest, mut earlier: Earlier) -> Earlier {
        if !earlier.resend {
            return earlier;
        }
        let router = &self.0;
        let plan = &earlier.plan;
        let receipts = self
            .send_publication(
                &plan.delivery,
                plan.stamp.clone(),
                plan.author.as_deref(),
                &plan.destinations,
                earlier.standing(),
                (router.options.clock)(),
            )
            .await;
        let learned = Settled {
            run: Some(router.options.run.to_string()),
            outcomes: outcomes(&receipts),
            queued: earlier.settled.queued.clone(),
        };
        earlier.settled = earlier.settled.merged(learned.clone());
        if let Ok(ledger) = router.ledger() {
            let request = request.clone();
            ledger
                .history
                .report(move |log| requests::settle(log, &request, learned));
        }
        earlier
    }

    /// The audience a recorded publication first had, each with its outcome
    /// once one is known.
    fn recover(&self, deliveries: Vec<DeliveryRecord>) -> (Vec<Destination>, Vec<Option<Outcome>>) {
        let listed = lock(&self.0.state).listed();
        deliveries
            .into_iter()
            .map(|delivery| {
                let target = if delivery.recipient_session.starts_with(HANDLE_PREFIX) {
                    delivery.recipient_session.clone()
                } else {
                    listed
                        .iter()
                        .find(|peer| peer.session_id.to_string() == delivery.recipient_session)
                        .map_or_else(String::new, |peer| peer.target.clone())
                };
                let unresolved = delivery.status == PENDING || delivery.status == STATUS_UNKNOWN;
                let outcome =
                    (!unresolved).then(|| (delivery.status.clone(), delivery.reason.clone()));
                let destination = Destination {
                    target,
                    session: delivery.recipient_session,
                    title: delivery.recipient_name.unwrap_or_default(),
                    handle: delivery.recipient_handle,
                    node: None,
                };
                (destination, outcome)
            })
            .unzip()
    }

    /// Sends `delivery` under `stamp` to each destination whose outcome is
    /// not `settled` yet, and records what became of it. The copy for the
    /// session the history keys by `author` is marked as the thread root
    /// author's. A persistent agent's queue answers at once; its drain
    /// settles in the background.
    pub(super) async fn send_publication(
        &self,
        delivery: &Delivery,
        stamp: ChainStamp,
        author: Option<&str>,
        destinations: &[Destination],
        settled: Vec<Option<Outcome>>,
        now: u64,
    ) -> Vec<RecipientReceipt> {
        let router = &self.0;
        let admissions: Vec<Option<Admission>> = {
            let mut state = lock(&router.state);
            destinations
                .iter()
                .zip(&settled)
                .map(|(destination, settled)| {
                    if settled.is_some() {
                        return None;
                    }
                    let stale = destination.node.as_ref().is_some_and(|node| {
                        !state.endpoints.values().any(|linked| {
                            linked.node.id == *node
                                && linked
                                    .roster
                                    .iter()
                                    .any(|peer| peer.target == destination.target)
                        })
                    });
                    Some(if destination.target.is_empty() || stale {
                        Admission::Answer(SendReceipt::new(
                            STATUS_REFUSED,
                            &delivery.message_id,
                            Some(STALE_TARGET),
                        ))
                    } else {
                        let mut copy = delivery.clone();
                        if let Some(thread) = &mut copy.thread {
                            thread.root_author = author == Some(destination.session.as_str());
                        }
                        state.route(
                            &destination.target,
                            copy,
                            stamp.clone(),
                            now,
                            &router.options,
                        )
                    })
                })
                .collect()
        };
        let sender_route = delivery.sender.route.target();
        let record = {
            let router = Arc::clone(router);
            let sender_route = sender_route.clone();
            let message_id = delivery.message_id.clone();
            move |session: String, receipt: &SendReceipt| {
                if let Ok(ledger) = router.ledger() {
                    ledger.history.receipt(
                        sender_route.clone(),
                        message_id.clone(),
                        session,
                        receipt.status.clone(),
                        receipt.reason.clone(),
                    );
                }
            }
        };
        let sends: Vec<_> = destinations
            .iter()
            .zip(admissions)
            .map(|(destination, admission)| {
                let admission = admission?;
                let router = Arc::clone(router);
                if let Admission::Queued { message_id, .. } = &admission {
                    let queued = SendReceipt::new(STATUS_QUEUED, message_id, Some(QUEUED_AT_HUB));
                    let (record, session) = (record.clone(), destination.session.clone());
                    smol::spawn(async move {
                        let receipt = router.settle(admission).await;
                        record(session, &receipt);
                    })
                    .detach();
                    return Some(smol::spawn(async move { queued }));
                }
                Some(smol::spawn(router.settle(admission)))
            })
            .collect();
        let mut receipts = Vec::with_capacity(destinations.len());
        for ((destination, send), settled) in destinations.iter().zip(sends).zip(settled) {
            let (status, reason) = match (send, settled) {
                (Some(send), _) => {
                    let receipt = send.await;
                    record(destination.session.clone(), &receipt);
                    (receipt.status, receipt.reason)
                }
                (None, Some(settled)) => settled,
                (None, None) => (STATUS_UNKNOWN.to_owned(), None),
            };
            receipts.push(destination.receipt(status, reason));
        }
        receipts
    }
}

/// The live sessions `audience` reaches, then the persistent agents whose
/// definitions subscribe to it and that no live session already speaks
/// for, up to `room` together with a thread root's `author`, and how many
/// more matched. The publisher's own agent is never one of them, and an
/// author's agent takes the reply in its queue only. They come in the order
/// the history lists a message's deliveries, so a retry answers in the
/// same order.
pub(super) fn audience(
    mut peers: Vec<PeerInfo>,
    subscribers: Vec<Subscriber>,
    audience: &PeerAudience,
    room: usize,
    publisher: Option<AgentId>,
    author: Option<RootAuthor>,
) -> (Vec<Destination>, usize) {
    if let Some(author) = &author {
        let queued = author.destination.target.starts_with(HANDLE_PREFIX);
        peers.retain(|peer| {
            peer.target != author.destination.target && !(queued && peer.agent == author.agent)
        });
    }
    let room = room.saturating_sub(usize::from(author.is_some()));
    let (mut live, skipped) = audience_members(peers, audience, room);
    forget_shared_handles(&mut live);
    let speaking: Vec<AgentId> = live
        .iter()
        .filter_map(|peer| peer.agent)
        .chain(author.as_ref().and_then(|author| author.agent))
        .collect();
    let mut durable = subscribers.into_iter().filter(|subscriber| {
        Some(subscriber.agent) != publisher
            && !speaking.contains(&subscriber.agent)
            && subscribed(
                audience,
                &subscriber.subscriptions.topics,
                subscriber.subscriptions.broadcasts,
            )
    });
    let mut chosen: Vec<Destination> = live.into_iter().map(Destination::live).collect();
    chosen.extend(
        durable
            .by_ref()
            .take(room.saturating_sub(chosen.len()))
            .map(Destination::durable),
    );
    chosen.extend(author.map(|author| author.destination));
    chosen.sort_by(|left, right| (&left.title, &left.session).cmp(&(&right.title, &right.session)));
    (chosen, skipped + durable.count())
}
