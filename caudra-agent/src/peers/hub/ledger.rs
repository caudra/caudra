//! The hub's side of the history and consumer groups every node shares: it
//! runs each node's [`WorkOp`]s, [`HistoryRead`]s, [`HistoryNote`]s and
//! publications on its own history, the one writer, and records the direct
//! mail it routes.

use std::sync::Arc;

use caudra_providers::PeerAudience;
use caudra_storage::chains::ChainStamp;
use caudra_storage::id::AgentId;
use caudra_storage::messages::{
    DeliveryRecord, HistoryChannel, MessageLog, MessageLogError, MessageRecipient, PENDING,
    WorkFence, WorkFilter, WorkRefusal, Worker,
};
use futures_lite::future;

use super::super::ledger::{
    ChannelRead, HistoryAnswer, HistoryNote, HistoryRead, LedgerFailure, PublishRefusal,
    PublishRefusalKind, WorkAnswer, WorkClaim, WorkOp,
};
use super::super::mail::{MailError, MailFrame};
use super::super::topics::pattern_matches;
use super::super::work::{parked_by_screening, tally};
use super::super::{
    Delivery, HANDLE_PREFIX, INVALID_TARGET, NOT_RECORDED, PeerInfo, PublishReceipt,
    RecipientReceipt, Route, STALE_TARGET, STATUS_CONSUMED, STATUS_DELIVERED, STATUS_DROPPED,
    STATUS_HELD, STATUS_QUEUED, STATUS_RATE_LIMITED, STATUS_REFUSED, STATUS_REJECTED,
    STATUS_UNAVAILABLE, STATUS_UNKNOWN, SendReceipt, WorkAction, audience_members,
    check_publication, forget_shared_handles, handle_address, lock, recipient_room, subscribed,
};
use super::command::{HubHistory, NO_HUB_HISTORY, rows};
use super::{
    Admission, HUB_FULL, HUB_STORE, MailConnection, MailRouter, MailStore, MailTask, NOT_ATTESTED,
    QUEUED_AT_HUB, QueueRefusal, Router, RouterState, Subscriber,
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

/// The status a recipient's delivery settled with, and why.
type Outcome = (String, Option<String>);

/// One destination of a publication, and the session the history keys its
/// outcome by.
#[derive(Debug, Clone)]
struct Destination {
    /// A route, or `@alias#agt_...` for a persistent agent's queue.
    target: String,
    session: String,
    title: String,
    handle: Option<String>,
}

impl Destination {
    fn live(peer: PeerInfo) -> Self {
        Self {
            session: peer.session_id.to_string(),
            target: peer.target,
            title: peer.name,
            handle: peer.handle,
        }
    }

    fn durable_target(alias: &str, agent: AgentId) -> String {
        format!("{}#{agent}", handle_address(alias))
    }

    fn durable(subscriber: Subscriber) -> Self {
        let target = Self::durable_target(&subscriber.alias, subscriber.agent);
        Self {
            session: target.clone(),
            target,
            title: subscriber.alias.clone(),
            handle: Some(subscriber.alias),
        }
    }

    fn recipient(&self) -> MessageRecipient {
        MessageRecipient {
            session: self.session.clone(),
            name: Some(self.title.clone()),
            handle: self.handle.clone(),
        }
    }

    fn receipt(&self, status: String, reason: Option<String>) -> RecipientReceipt {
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
    fn note(&self, session: String, durable: Option<String>, note: HistoryNote, now_ms: u64) {
        self.history.report(move |log| match note {
            HistoryNote::Reached {
                sender_route,
                message_id,
                name,
                handle,
                status,
                reason,
            } => {
                let queued = match (durable, log.recorded(&sender_route, &message_id)?) {
                    (Some(durable), Some(seq)) => log
                        .deliveries(&[seq])?
                        .into_iter()
                        .any(|delivery| delivery.recipient_session == durable)
                        .then_some(durable),
                    _ => None,
                };
                log.transition(
                    &sender_route,
                    &message_id,
                    &MessageRecipient {
                        session: queued.unwrap_or(session),
                        name: Some(name),
                        handle,
                    },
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
        Err(reason) => Err(LedgerFailure::Unavailable { reason }),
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
            let channel = match channel {
                ChannelRead::Topic { topic } => HistoryChannel::Topics(vec![topic]),
                ChannelRead::Broadcast => HistoryChannel::Broadcast,
                ChannelRead::Direct { peer } => HistoryChannel::Direct {
                    session: session.to_owned(),
                    peer,
                },
            };
            let messages = log.history(&channel, before, rows(limit))?;
            let seqs: Vec<i64> = messages.iter().map(|message| message.seq).collect();
            HistoryAnswer::Page {
                deliveries: log.deliveries(&seqs)?,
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
            .ok_or_else(|| LedgerFailure::unavailable(NO_HUB_HISTORY))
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
        let (route, durable) = {
            let state = lock(&router.state);
            state.helloed(self.endpoint)?;
            let route = state.attested_route(self.endpoint, route);
            let durable = route
                .as_ref()
                .ok()
                .and_then(|route| state.durable_queue(self.endpoint, route));
            (route, durable)
        };
        let noted = match &note {
            HistoryNote::Reached { status, .. } => NOTED_STATUSES.contains(&status.as_str()),
            HistoryNote::Seen { .. } => true,
        };
        if let (Ok(route), Ok(ledger), true) = (route, router.ledger(), noted) {
            let session = route.session.to_string();
            ledger.note(session, durable, note, (router.options.clock)());
        }
        Ok(())
    }

    pub(super) fn publish(
        &self,
        id: u64,
        delivery: Delivery,
    ) -> Result<Option<MailTask>, MailError> {
        let outbound = {
            let state = lock(&self.router.0.state);
            state.helloed(self.endpoint)?;
            state.endpoints[&self.endpoint].outbound.clone()
        };
        let (router, endpoint) = (self.router.clone(), self.endpoint);
        Ok(Some(Box::pin(async move {
            let result = router.publish(endpoint, delivery).await.map(Box::new);
            let _ = outbound
                .send_async(MailFrame::Published { id, result })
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
        let router = &self.router.0;
        let now = (router.options.clock)();
        let (placed, outbound) = {
            let mut state = lock(&router.state);
            state.helloed(self.endpoint)?;
            let placed = state.placed(self.endpoint, &target, &mut delivery, now, &router.options);
            (placed, state.endpoints[&self.endpoint].outbound.clone())
        };
        let message_id = delivery.message_id.clone();
        let sender_route = delivery.sender.route.target();
        let session = recipient_session(&target);
        let admission = match (placed, router.ledger()) {
            (Err(answer), _) => *answer,
            (Ok(_), Err(failure)) => Admission::Answer(SendReceipt::new(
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
                match future::block_on(
                    ledger
                        .history
                        .record(delivery.history_entry(now), vec![recipient]),
                ) {
                    Ok(_) => {
                        lock(&router.state).route(&target, delivery, stamp, now, &router.options)
                    }
                    Err(error) => Admission::Answer(SendReceipt::new(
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
            let _ = outbound.send_async(MailFrame::Sent { id, receipt }).await;
        }))
    }
}

/// The session a direct message to `target` is recorded for: the route's,
/// or the messaging name itself.
fn recipient_session(target: &str) -> String {
    if target.starts_with(HANDLE_PREFIX) {
        return target.to_owned();
    }
    Route::parse(target).map_or_else(|_| target.to_owned(), |route| route.session.to_string())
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
    /// Publishes `delivery` from a session of `endpoint`, once the hub
    /// attests it, in a chain its cause places it in.
    async fn publish(
        &self,
        endpoint: u64,
        delivery: Delivery,
    ) -> Result<PublishReceipt, PublishRefusal> {
        let router = &self.0;
        let now = (router.options.clock)();
        self.fan_out(delivery, |state, delivery| {
            let sender = state
                .attest(endpoint, delivery, now, &router.options)
                .map_err(|(status, reason)| {
                    let kind = match status {
                        STATUS_RATE_LIMITED => PublishRefusalKind::RateLimited,
                        STATUS_UNAVAILABLE => PublishRefusalKind::Unavailable,
                        _ => PublishRefusalKind::Refused,
                    };
                    PublishRefusal::new(kind, reason)
                })?;
            let stamp = state
                .place(endpoint, &sender, delivery)
                .map_err(QueueRefusal::publish_refusal)?;
            Ok((stamp, Some(sender)))
        })
        .await
    }

    /// Records `delivery`, a topic or broadcast message `placed` attests and
    /// stamps, with the work it queues for consumer groups, and sends it to
    /// every live session it reaches and every persistent agent whose
    /// definition subscribes to it, up to the history's fan-out. Sending a
    /// recorded message again reaches the audience it first had, again
    /// only where its outcome is still unknown.
    pub(super) async fn fan_out(
        &self,
        mut delivery: Delivery,
        placed: impl FnOnce(
            &mut RouterState<S>,
            &mut Delivery,
        ) -> Result<(ChainStamp, Option<PeerInfo>), PublishRefusal>,
    ) -> Result<PublishReceipt, PublishRefusal> {
        let router = &self.0;
        let ledger = router.ledger().map_err(|failure| {
            PublishRefusal::new(PublishRefusalKind::Unavailable, failure.reason())
        })?;
        let unrecorded = |error: String| {
            PublishRefusal::new(
                PublishRefusalKind::Unavailable,
                format!("{NOT_RECORDED}: {error}"),
            )
        };
        check_publication(&delivery.audience, &delivery.text)
            .map_err(|reason| PublishRefusal::new(PublishRefusalKind::Refused, reason))?;
        let groups = ledger
            .history
            .group_destinations(&delivery.audience)
            .await
            .map_err(unrecorded)?;
        let room = recipient_room(groups, ledger.max_fanout)
            .map_err(|reason| PublishRefusal::new(PublishRefusalKind::GroupFull, reason))?;
        self.refresh_detached();
        let (stamp, chosen, skipped) = {
            let mut state = lock(&router.state);
            let (stamp, sender) = placed(&mut state, &mut delivery)?;
            let subscribers = state.store.subscribers().map_err(|error| {
                tracing::warn!(%error, "subscribed agents not read");
                PublishRefusal::new(PublishRefusalKind::Unavailable, HUB_STORE)
            })?;
            let peers = state
                .listed()
                .into_iter()
                .filter(|peer| {
                    sender
                        .as_ref()
                        .is_none_or(|sender| peer.target != sender.target)
                })
                .collect();
            let publisher = sender.and_then(|sender| sender.agent);
            let (chosen, skipped) =
                audience(peers, subscribers, &delivery.audience, room, publisher);
            (stamp, chosen, skipped)
        };
        let entry = delivery.history_entry((router.options.clock)());
        let recipients: Vec<MessageRecipient> = chosen.iter().map(Destination::recipient).collect();
        let max_work = ledger.max_fanout.saturating_sub(chosen.len());
        let (queued, earlier) = ledger
            .history
            .decide(move |log| {
                let earlier = log.recorded(&entry.sender.route, &entry.message_id)?;
                let recipients = if earlier.is_some() {
                    Vec::new()
                } else {
                    recipients
                };
                let recorded = log.record_publication(&entry, &recipients, max_work)?;
                let earlier = earlier.map(|seq| log.deliveries(&[seq])).transpose()?;
                Ok((recorded.work, earlier))
            })
            .await
            .map_err(unrecorded)?
            .map_err(|refusal| {
                let kind = match refusal {
                    WorkRefusal::BacklogFull(_)
                    | WorkRefusal::OutstandingFull
                    | WorkRefusal::GroupFanout { .. } => PublishRefusalKind::GroupFull,
                    _ => PublishRefusalKind::Unavailable,
                };
                PublishRefusal::new(kind, refusal.to_string())
            })?;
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
                &destinations,
                settled,
                (router.options.clock)(),
            )
            .await;
        Ok(PublishReceipt {
            message_id: delivery.message_id,
            audience: delivery.audience,
            recipients: receipts,
            skipped,
            queued,
        })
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
                };
                (destination, outcome)
            })
            .unzip()
    }

    /// Sends `delivery` under `stamp` to each destination whose outcome is
    /// not `settled` yet, and records what became of it. A persistent
    /// agent's queue answers at once; its drain settles in the background.
    async fn send_publication(
        &self,
        delivery: &Delivery,
        stamp: ChainStamp,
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
                    Some(if destination.target.is_empty() {
                        Admission::Answer(SendReceipt::new(
                            STATUS_REFUSED,
                            &delivery.message_id,
                            Some(STALE_TARGET),
                        ))
                    } else {
                        state.route(
                            &destination.target,
                            delivery.clone(),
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
/// for, up to `room` together, and how many more matched. The publisher's
/// own agent is never one of them. They come in the order the history
/// lists a message's deliveries, so a retry answers in the same order.
fn audience(
    peers: Vec<PeerInfo>,
    subscribers: Vec<Subscriber>,
    audience: &PeerAudience,
    room: usize,
    publisher: Option<AgentId>,
) -> (Vec<Destination>, usize) {
    let (mut live, skipped) = audience_members(peers, audience, room);
    forget_shared_handles(&mut live);
    let speaking: Vec<AgentId> = live.iter().filter_map(|peer| peer.agent).collect();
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
    chosen.sort_by(|left, right| (&left.title, &left.session).cmp(&(&right.title, &right.session)));
    (chosen, skipped + durable.count())
}
