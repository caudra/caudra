//! The hub's side of commissions: it runs every [`CommissionOp`] on its
//! history, the one writer, on its own clock, for the agent whose alias the
//! hub granted the calling session. It mails a request to its assignee and
//! an outcome to its requester through the durable queue, fails what passes
//! its deadline, and takes a lease back from the session holding it.

use std::sync::{Arc, Weak};

use caudra_providers::PeerAudience;
use caudra_storage::agents::Resolution;
use caudra_storage::chains::ChainStamp;
use caudra_storage::id::{AgentId, CommissionId};
use caudra_storage::messages::{
    Approval, Commission, CommissionError, CommissionPage, CommissionQuery, DEADLINE_EXCEEDED,
    ListedCommission, MessageLog, MessageLogError, MessageRecipient, NewCommission, Requested,
    Worker,
};
use caudra_storage::sessions::PermissionMode;
use futures_lite::future;
use thiserror::Error;
use tracing::warn;

use super::super::commission::{
    CommissionAnswer, CommissionFinish, CommissionOp, CommissionTag, agent_address,
};
use super::super::ledger::LedgerFailure;
use super::super::mail::{MailError, MailFrame, SenderNode};
use super::super::script::script_session;
use super::super::{
    Delivery, HANDLE_PREFIX, INVALID_TARGET, NOT_RECORDED, Route, STATUS_HELD, STATUS_QUEUED,
    STATUS_UNAVAILABLE, SendReceipt, Sender, UNKNOWN_HANDLE, WireMode, lock, message_name,
    parse_handle, token, wall_ms,
};
use super::command::{HubHistory, rows};
use super::{
    ALIAS_AGENT_REQUIRED, ALIAS_RETIRED, Admission, MailConnection, MailRouter, MailStore,
    MailTask, NOT_ATTESTED, QUEUED_AT_HUB, Router, RouterState, root,
};

pub const NO_AGENT: &str =
    "Only a session holding a messaging name the hub granted takes part in commissions";
pub const NOT_INVOLVED: &str = "Only a commission's requester or assignee may read it";
pub const REQUESTER_ONLY: &str = "Only a commission's requester may cancel it";
pub const SELF_COMMISSION: &str = "An agent cannot commission itself";
pub const CANCELLED_BY_REQUESTER: &str = "Its requester cancelled it";
pub const CANCELLED_BY_OWNER: &str = "Its owner cancelled it";
pub const AWAITING_APPROVAL: &str = "The hub holds it until the assignee's owner approves it";
/// The name outcome mail goes out under.
const OUTCOME_SENDER: &str = "commissions";
/// An assignee whose definition holds every inbound message needs its
/// owner's approval of each request.
const HOLD_POLICY: &str = "hold";
/// How soon a deadline sweep the hub could not run is tried again.
const SWEEP_RETRY_MS: u64 = 5_000;

/// Why the hub's owner could not act on a commission.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OwnerRefusal {
    #[error("no commission {0}")]
    Unknown(CommissionId),
    #[error("commission revision {current} is current, not {expected}")]
    Stale { expected: u32, current: u32 },
    /// The commission is not in a state that allows it.
    #[error("{0}")]
    WrongState(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Unavailable(String),
}

impl OwnerRefusal {
    /// The refusal `error` answers the owner, unless the history failed.
    fn of(error: CommissionError) -> Result<Self, MessageLogError> {
        Ok(match error {
            CommissionError::Unknown(id) => Self::Unknown(id),
            CommissionError::RevisionConflict { expected, current } => {
                Self::Stale { expected, current }
            }
            CommissionError::Invalid(_) => Self::Invalid(error.to_string()),
            CommissionError::Log(MessageLogError::Refused(refusal)) => {
                Self::WrongState(refusal.to_string())
            }
            CommissionError::Log(error) => return Err(error),
            CommissionError::WrongState { .. }
            | CommissionError::NotAssignee
            | CommissionError::ApprovalPending
            | CommissionError::IdempotencyMismatch
            | CommissionError::TooManyOpen { .. } => Self::WrongState(error.to_string()),
        })
    }
}

impl From<LedgerFailure> for OwnerRefusal {
    fn from(failure: LedgerFailure) -> Self {
        Self::Unavailable(failure.reason())
    }
}

/// The agent a session acts as: the one its granted alias is pinned to.
struct Acting {
    agent: AgentId,
    /// `@alias#agt_...`, which reaches the agent wherever it runs.
    address: String,
    session: String,
    handle: String,
}

impl<S> RouterState<S> {
    fn acting(&mut self, endpoint: u64, route: &Route) -> Result<Acting, LedgerFailure>
    where
        S: MailStore,
    {
        let handle = self
            .owners
            .iter()
            .find(|(_, owner)| owner.endpoint == endpoint && owner.session == route.session)
            .map(|(alias, _)| alias.clone())
            .ok_or_else(|| refused(NO_AGENT))?;
        let pin = self
            .store
            .pin(&handle)
            .map_err(LedgerFailure::unavailable)?
            .ok_or_else(|| refused(NO_AGENT))?;
        Ok(Acting {
            address: agent_address(&handle, &pin.agent),
            agent: pin.agent,
            session: route.session.to_string(),
            handle,
        })
    }

    /// The agent `target`, `@alias` or `@alias#agt_...`, names, with the
    /// address that reaches it and whether its owner approves each request.
    fn assignee(&mut self, target: &str) -> Result<(AgentId, String, bool), LedgerFailure>
    where
        S: MailStore,
    {
        let alias = target
            .strip_prefix(HANDLE_PREFIX)
            .ok_or_else(|| refused(INVALID_TARGET))?;
        let (alias, agent) = match alias.split_once('#') {
            Some((alias, agent)) => (
                alias,
                Some(
                    agent
                        .parse::<AgentId>()
                        .map_err(|_| refused(INVALID_TARGET))?,
                ),
            ),
            None => (alias, None),
        };
        let alias = parse_handle(alias).map_err(|reason| refused(&reason))?;
        let agent = match self
            .store
            .resolve(&alias, agent.as_ref())
            .map_err(LedgerFailure::unavailable)?
        {
            Resolution::Agent { agent, .. } => agent.id,
            Resolution::Retired { .. } => return Err(refused(ALIAS_RETIRED)),
            Resolution::RequiresAgentId => return Err(refused(ALIAS_AGENT_REQUIRED)),
            Resolution::Unknown => return Err(refused(UNKNOWN_HANDLE)),
        };
        let needs_approval = self
            .store
            .revision(&agent)
            .map_err(LedgerFailure::unavailable)?
            .is_some_and(|revision| revision.definition.inbound_policy == HOLD_POLICY);
        Ok((agent, agent_address(&alias, &agent), needs_approval))
    }
}

fn refused(reason: &str) -> LedgerFailure {
    LedgerFailure::Refused {
        reason: reason.to_owned(),
    }
}

/// The failure an admission that never went out answers with.
fn admission_failure(admission: Admission) -> LedgerFailure {
    match admission {
        Admission::Answer(receipt) if receipt.status == STATUS_UNAVAILABLE => {
            LedgerFailure::unavailable(receipt.reason.unwrap_or(receipt.status))
        }
        Admission::Answer(receipt) => LedgerFailure::Refused {
            reason: receipt.reason.unwrap_or(receipt.status),
        },
        Admission::Forward(_) | Admission::Queued { .. } => {
            LedgerFailure::unavailable(NOT_RECORDED)
        }
    }
}

/// Runs `job` on the history after everything queued before it. A refused
/// change answers its reason; a history that could not answer is unavailable.
async fn commissions<T: Send + 'static>(
    ledger: &HubHistory,
    job: impl FnOnce(&mut MessageLog) -> Result<T, CommissionError> + Send + 'static,
) -> Result<T, LedgerFailure> {
    let decided = ledger
        .history
        .query(move |log| match job(log) {
            Ok(value) => Ok(Ok(value)),
            Err(CommissionError::Log(MessageLogError::Refused(refusal))) => {
                Ok(Err(refusal.to_string()))
            }
            Err(CommissionError::Log(error)) => Err(error),
            Err(refusal) => Ok(Err(refusal.to_string())),
        })
        .await;
    match decided {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(reason)) => Err(LedgerFailure::Refused { reason }),
        Err(reason) => Err(LedgerFailure::Unavailable { reason }),
    }
}

fn load(log: &mut MessageLog, id: CommissionId) -> Result<Commission, CommissionError> {
    log.commissions()
        .commission(&id)?
        .ok_or(CommissionError::Unknown(id))
}

/// `id`, once `agent` is its assignee.
fn assigned_to(
    log: &mut MessageLog,
    id: CommissionId,
    agent: AgentId,
) -> Result<Commission, CommissionError> {
    let commission = load(log, id)?;
    if commission.assignee != agent {
        return Err(CommissionError::NotAssignee);
    }
    Ok(commission)
}

/// What the requester of `commission` reads of how it finished.
fn outcome_text(commission: &Commission) -> String {
    let mut text = format!("Commission {} {}.", commission.id, commission.state);
    if let Some(result) = &commission.result {
        text.push_str(&format!("\nResult: {result}"));
    }
    for reference in &commission.evidence {
        text.push_str(&format!("\nEvidence: {reference}"));
    }
    if let Some(reason) = &commission.reason {
        text.push_str(&format!("\nReason: {reason}"));
    }
    text
}

/// What the hub attests about a request for `commission` it mails.
fn request_tag(commission: &Commission, approved: bool) -> CommissionTag {
    CommissionTag {
        id: commission.id,
        deadline_ms: commission.deadline_ms,
        outcome: None,
        approved,
        finish: None,
    }
}

/// The hub's mail to the requester of a finished `commission`, sent from a
/// fresh route nothing listens on, so nothing can reply to it. It is no
/// script's message: the requester knows it by its commission tag, which only
/// the hub sets. `assignee` is the alias the assignee holds.
fn outcome_delivery(
    commission: &Commission,
    assignee: Option<String>,
    hub: &SenderNode,
) -> Result<Delivery, String> {
    Ok(Delivery {
        message_id: message_name()?,
        issued_ms: wall_ms(),
        target: commission.requester_route.clone(),
        sender: Sender {
            route: Route {
                host: token()?,
                session: script_session(OUTCOME_SENDER),
                generation: token()?,
            },
            name: OUTCOME_SENDER.into(),
            handle: None,
            canonical_cwd: None,
            mode: WireMode::Build,
            permission_mode: PermissionMode::Ask,
            external: false,
            automation: None,
            node: Some(hub.clone()),
            ingress_token: None,
            external_hold: false,
        },
        text: outcome_text(commission),
        reply_to: None,
        reply_sender: None,
        audience: PeerAudience::Direct,
        cause: None,
        chain: None,
        commission: Some(CommissionTag {
            outcome: Some(commission.state),
            finish: Some(Box::new(CommissionFinish {
                assignee,
                result: commission.result.clone(),
                evidence: commission.evidence.clone(),
                reason: commission.reason.clone(),
                chain: commission
                    .chain
                    .as_ref()
                    .map(|chain| chain.chain_id.clone()),
            })),
            ..request_tag(commission, false)
        }),
    })
}

impl<S: MailStore> MailConnection<S> {
    pub(super) fn commission(
        &self,
        id: u64,
        route: &str,
        op: CommissionOp,
    ) -> Result<Option<MailTask>, MailError> {
        let router = Arc::clone(&self.router.0);
        let outbound = {
            let state = lock(&router.state);
            state.helloed(self.endpoint)?;
            state.endpoints[&self.endpoint].outbound.clone()
        };
        let (endpoint, route) = (self.endpoint, route.to_owned());
        Ok(Some(Box::pin(async move {
            let result = router
                .commission(endpoint, &route, op)
                .await
                .map(|mut answer| {
                    answer.fit(id);
                    Box::new(answer)
                });
            let _ = outbound
                .send_async(MailFrame::Commissioned { id, result })
                .await;
        })))
    }
}

impl<S: MailStore> Router<S> {
    async fn commission(
        self: &Arc<Self>,
        endpoint: u64,
        route: &str,
        op: CommissionOp,
    ) -> Result<CommissionAnswer, LedgerFailure> {
        let ledger = self.ledger()?;
        let now = (self.options.clock)();
        let (route, acting) = {
            let mut state = lock(&self.state);
            let route = state.attested_route(endpoint, route)?;
            let acting = state.acting(endpoint, &route)?;
            (route, acting)
        };
        let agent = acting.agent;
        let commission = |commission: Commission| CommissionAnswer::Commission {
            commission: Box::new(commission),
        };
        let changes = !matches!(
            op,
            CommissionOp::Request { .. }
                | CommissionOp::Show { .. }
                | CommissionOp::List { .. }
                | CommissionOp::Renew { .. }
                | CommissionOp::Progress { .. }
        );
        let answer = match op {
            CommissionOp::Request {
                target,
                key,
                deadline_ms,
                delivery,
            } => {
                self.request(
                    endpoint,
                    &route,
                    acting,
                    (&target, key, deadline_ms),
                    *delivery,
                )
                .await?
            }
            CommissionOp::Show { commission: id } => {
                let shown = commissions(ledger, move |log| load(log, id)).await?;
                if shown.requester != agent && shown.assignee != agent {
                    return Err(refused(NOT_INVOLVED));
                }
                commission(shown)
            }
            CommissionOp::List { limit } => CommissionAnswer::Commissions {
                commissions: commissions(ledger, move |log| {
                    log.commissions().of_agent(&agent, rows(limit))
                })
                .await?,
                cut: false,
            },
            CommissionOp::Accept { commission: id } => commission(
                commissions(ledger, move |log| {
                    let current = assigned_to(log, id, agent)?;
                    log.commissions().accept(&id, &agent, current.revision, now)
                })
                .await?,
            ),
            CommissionOp::Decline {
                commission: id,
                reason,
            } => {
                let declined = commissions(ledger, move |log| {
                    let current = assigned_to(log, id, agent)?;
                    log.commissions()
                        .decline(&id, &agent, current.revision, &reason, now)
                })
                .await?;
                self.report_outcome(&declined).await;
                commission(declined)
            }
            CommissionOp::Claim { commission: id } => {
                let worker = Worker {
                    session: acting.session,
                    route: route.target(),
                    name: None,
                    handle: Some(acting.handle),
                };
                let claimed = commissions(ledger, move |log| {
                    let current = assigned_to(log, id, agent)?;
                    log.commissions()
                        .claim(&id, &agent, &worker, current.revision, now)
                })
                .await?;
                CommissionAnswer::Claimed {
                    commission: Box::new(claimed.commission),
                    token: claimed.token,
                    until_ms: claimed.lease_until_ms,
                }
            }
            CommissionOp::Renew {
                commission: id,
                token,
            } => CommissionAnswer::Renewed {
                until_ms: commissions(ledger, move |log| {
                    assigned_to(log, id, agent)?;
                    log.commissions().renew(&id, &token, now)
                })
                .await?,
            },
            CommissionOp::Progress {
                commission: id,
                token,
                note,
            } => commission(
                commissions(ledger, move |log| {
                    assigned_to(log, id, agent)?;
                    log.commissions().progress(&id, &token, &note, now)
                })
                .await?,
            ),
            CommissionOp::Complete {
                commission: id,
                token,
                result,
                evidence,
            } => {
                let completed = commissions(ledger, move |log| {
                    assigned_to(log, id, agent)?;
                    log.commissions()
                        .complete(&id, &token, &result, &evidence, now)
                })
                .await?;
                self.report_outcome(&completed).await;
                commission(completed)
            }
            CommissionOp::Fail {
                commission: id,
                token,
                reason,
            } => {
                let failed = commissions(ledger, move |log| {
                    assigned_to(log, id, agent)?;
                    log.commissions().fail(&id, &token, &reason, now)
                })
                .await?;
                self.report_outcome(&failed).await;
                commission(failed)
            }
            CommissionOp::Cancel {
                commission: id,
                reason,
            } => {
                let (cancelled, holder) = commissions(ledger, move |log| {
                    let current = load(log, id)?;
                    if current.requester != agent {
                        return Ok(Err(REQUESTER_ONLY));
                    }
                    let holder = log.commissions().holder(&id)?;
                    let cancelled =
                        log.commissions()
                            .cancel(&id, current.revision, &reason, now)?;
                    Ok(Ok((cancelled, holder)))
                })
                .await?
                .map_err(refused)?;
                if let Some(holder) = holder {
                    self.revoke(id, &holder, CANCELLED_BY_REQUESTER);
                }
                commission(cancelled)
            }
        };
        if changes {
            self.commissions_changed();
        }
        Ok(answer)
    }

    fn commissions_changed(&self) {
        lock(&self.state).store.commissions_changed();
    }

    /// Mails the request the owner approved to its assignee, through the
    /// durable queue as any request. One that cannot go out is cancelled,
    /// and its requester told why.
    async fn release(
        self: &Arc<Self>,
        commission: Commission,
        held_mail: &str,
    ) -> Result<Commission, OwnerRefusal> {
        let reason = match serde_json::from_str::<Delivery>(held_mail) {
            Ok(mut delivery) => {
                delivery.commission = Some(request_tag(&commission, true));
                let target = delivery.target.clone();
                let stamp = delivery.chain.clone().unwrap_or_else(|| root(&delivery));
                let receipt = self.mail(delivery, &target, stamp);
                if receipt.status == STATUS_QUEUED {
                    return Ok(commission);
                }
                receipt.reason.unwrap_or(receipt.status)
            }
            Err(error) => error.to_string(),
        };
        let (id, now) = (commission.id, (self.options.clock)());
        let cancelled = owned(self.ledger()?, move |log| {
            let current = load(log, id)?;
            log.commissions()
                .cancel(&id, current.revision, &reason, now)
        })
        .await?;
        self.commissions_changed();
        self.report_outcome(&cancelled).await;
        Ok(cancelled)
    }

    /// Records the request `delivery` carries for the agent `target` names,
    /// once the hub admits it as any send, and mails it to the assignee's
    /// durable queue. A key the requester used before answers its first
    /// commission and mails nothing.
    async fn request(
        self: &Arc<Self>,
        endpoint: u64,
        route: &Route,
        requester: Acting,
        (target, key, deadline_ms): (&str, String, Option<u64>),
        mut delivery: Delivery,
    ) -> Result<CommissionAnswer, LedgerFailure> {
        if delivery.sender.route != *route {
            return Err(refused(NOT_ATTESTED));
        }
        let ledger = self.ledger()?;
        let now = (self.options.clock)();
        let (assignee, address, stamp, needs_approval) = {
            let mut state = lock(&self.state);
            let (assignee, address, needs_approval) = state.assignee(target)?;
            if assignee == requester.agent {
                return Err(refused(SELF_COMMISSION));
            }
            let stamp = state
                .placed(endpoint, &address, &mut delivery, now, &self.options)
                .map_err(|admission| admission_failure(*admission))?;
            state
                .check_hops(Some(&assignee), &stamp)
                .map_err(|refusal| {
                    admission_failure(refusal.answer(&delivery.message_id, &address))
                })?;
            (assignee, address, stamp, needs_approval)
        };
        let entry = delivery.history_entry(now);
        let held_mail = if needs_approval {
            delivery.target.clone_from(&address);
            delivery.chain = Some(stamp.clone());
            Some(
                serde_json::to_string(&delivery)
                    .map_err(|error| LedgerFailure::unavailable(error.to_string()))?,
            )
        } else {
            None
        };
        let new = NewCommission {
            requester: requester.agent,
            requester_route: requester.address,
            assignee,
            key,
            request: entry.clone(),
            deadline_ms,
            held_mail,
            chain: Some(stamp.clone()),
            mail_row: None,
        };
        let recipient = MessageRecipient {
            session: address.clone(),
            name: None,
            handle: None,
        };
        let requested = commissions(ledger, move |log| {
            let requested = log.commissions().request(&new, now)?;
            if matches!(requested, Requested::Created(_)) {
                log.record(&entry, &[recipient])?;
            }
            Ok(requested)
        })
        .await?;
        let commission = match requested {
            Requested::Replayed(commission) => {
                return Ok(CommissionAnswer::Requested {
                    commission: Box::new(commission),
                    receipt: None,
                });
            }
            Requested::Created(commission) => commission,
        };
        if commission.deadline_ms.is_some() {
            self.deadlines.notify(usize::MAX);
        }
        self.commissions_changed();
        if commission.approval == Approval::Pending {
            let receipt =
                SendReceipt::new(STATUS_HELD, &delivery.message_id, Some(AWAITING_APPROVAL));
            return Ok(CommissionAnswer::Requested {
                commission: Box::new(commission),
                receipt: Some(receipt),
            });
        }
        delivery.commission = Some(request_tag(&commission, false));
        let receipt = self.mail(delivery, &address, stamp);
        let commission = match receipt.status.as_str() {
            STATUS_QUEUED => commission,
            _ => {
                let (id, reason) = (commission.id, receipt.reason.clone().unwrap_or_default());
                commissions(ledger, move |log| {
                    let current = load(log, id)?;
                    log.commissions()
                        .cancel(&id, current.revision, &reason, now)
                })
                .await?
            }
        };
        Ok(CommissionAnswer::Requested {
            commission: Box::new(commission),
            receipt: Some(receipt),
        })
    }

    /// Queues `delivery` under `stamp` for `target`, an agent's durable
    /// address, answering at once: queued, or why not. The queue delivers it
    /// in the background and the history records what became of it.
    fn mail(self: &Arc<Self>, delivery: Delivery, target: &str, stamp: ChainStamp) -> SendReceipt {
        let (sender_route, message_id) =
            (delivery.sender.route.target(), delivery.message_id.clone());
        let now = (self.options.clock)();
        let admission = lock(&self.state).route(target, delivery, stamp, now, &self.options);
        let record = {
            let (router, target) = (Arc::clone(self), target.to_owned());
            move |receipt: &SendReceipt| {
                if let Ok(ledger) = router.ledger() {
                    ledger.history.receipt(
                        sender_route,
                        message_id,
                        target,
                        receipt.status.clone(),
                        receipt.reason.clone(),
                    );
                }
            }
        };
        let queued = match &admission {
            Admission::Answer(receipt) => {
                record(receipt);
                return receipt.clone();
            }
            Admission::Forward(forward) => forward.message_id.clone(),
            Admission::Queued { message_id, .. } => message_id.clone(),
        };
        let router = Arc::clone(self);
        smol::spawn(async move {
            let receipt = router.settle(admission).await;
            record(&receipt);
        })
        .detach();
        SendReceipt::new(STATUS_QUEUED, &queued, Some(QUEUED_AT_HUB))
    }

    /// Mails how `commission` finished to its requester's durable queue.
    /// Callers skip a requester that cancelled it itself.
    async fn report_outcome(self: &Arc<Self>, commission: &Commission) {
        let Ok(ledger) = self.ledger() else {
            return;
        };
        let assignee = lock(&self.state)
            .store
            .alias(&commission.assignee)
            .unwrap_or_else(|error| {
                warn!(%error, commission = %commission.id, "commission assignee alias unread");
                None
            });
        let delivery = match outcome_delivery(commission, assignee, &self.hub) {
            Ok(delivery) => delivery,
            Err(error) => {
                warn!(%error, commission = %commission.id, "commission outcome not mailed");
                return;
            }
        };
        let target = commission.requester_route.clone();
        let recipient = MessageRecipient {
            session: target.clone(),
            name: None,
            handle: None,
        };
        let entry = delivery.history_entry((self.options.clock)());
        if let Err(error) = ledger.history.record(entry, vec![recipient]).await {
            warn!(%error, commission = %commission.id, "commission outcome not recorded");
            return;
        }
        let stamp = root(&delivery);
        let receipt = self.mail(delivery, &target, stamp);
        if receipt.status != STATUS_QUEUED {
            warn!(
                reason = receipt.reason.as_deref().unwrap_or_default(),
                commission = %commission.id,
                "commission outcome not mailed"
            );
        }
    }

    /// Tells the session `holder` names that its lease on `id` is void.
    fn revoke(&self, id: CommissionId, holder: &str, reason: &str) {
        let Ok(route) = Route::parse(holder) else {
            return;
        };
        let state = lock(&self.state);
        for endpoint in state.endpoints.values() {
            if endpoint.host.as_deref() == Some(route.host.as_str()) {
                let _ = endpoint.outbound.try_send(MailFrame::Revoke {
                    route: holder.to_owned(),
                    commission: id,
                    reason: reason.to_owned(),
                });
            }
        }
    }

    /// Fails every commission past its deadline, takes back the leases on
    /// them, and mails their requesters. Answers the next deadline.
    async fn expire_commissions(self: &Arc<Self>) -> Option<u64> {
        let ledger = self.ledger().ok()?;
        let now = (self.options.clock)();
        let swept = commissions(ledger, move |log| {
            let mut commissions = log.commissions();
            let holders = commissions.overdue_holders(now)?;
            let expired = commissions.expire(now)?;
            Ok((holders, expired, commissions.next_deadline()?))
        })
        .await;
        let (holders, expired, next) = match swept {
            Ok(swept) => swept,
            Err(failure) => {
                warn!(reason = %failure.reason(), "commission deadlines not swept");
                return Some(now.saturating_add(SWEEP_RETRY_MS));
            }
        };
        for (id, holder) in holders {
            self.revoke(id, &holder, DEADLINE_EXCEEDED);
        }
        if !expired.is_empty() {
            self.commissions_changed();
        }
        for commission in &expired {
            self.report_outcome(commission).await;
        }
        next
    }
}

/// What the hub's owner does with commissions: reads them, approves or
/// rejects the requests that wait for an approval, and cancels them. The
/// owner acts as the user, never as an agent.
impl<S: MailStore> MailRouter<S> {
    pub async fn commissions(
        &self,
        query: CommissionQuery,
    ) -> Result<CommissionPage, OwnerRefusal> {
        owned(self.0.ledger()?, move |log| log.commissions().list(&query)).await
    }

    pub async fn commission(&self, id: CommissionId) -> Result<ListedCommission, OwnerRefusal> {
        owned(self.0.ledger()?, move |log| {
            log.commissions()
                .listed(&id)?
                .ok_or(CommissionError::Unknown(id))
        })
        .await
    }

    /// Approves the request `id` at revision `expected`, which mails it to
    /// its assignee. Approval is not acceptance: the assignee still accepts it.
    pub async fn approve_commission(
        &self,
        id: CommissionId,
        expected: u32,
    ) -> Result<Commission, OwnerRefusal> {
        let now = (self.0.options.clock)();
        let approved = owned(self.0.ledger()?, move |log| {
            log.commissions().approve(&id, expected, now)
        })
        .await?;
        self.0.commissions_changed();
        match approved.mail {
            Some(held_mail) => self.0.release(approved.commission, &held_mail).await,
            None => Ok(approved.commission),
        }
    }

    /// Rejects the request `id` at revision `expected`, which declines it
    /// and mails its requester why.
    pub async fn reject_commission(
        &self,
        id: CommissionId,
        expected: u32,
        reason: String,
    ) -> Result<Commission, OwnerRefusal> {
        let now = (self.0.options.clock)();
        let rejected = owned(self.0.ledger()?, move |log| {
            log.commissions().reject(&id, expected, &reason, now)
        })
        .await?;
        self.0.commissions_changed();
        self.0.report_outcome(&rejected).await;
        Ok(rejected)
    }

    /// Cancels commission `id` at revision `expected` as its requester's
    /// cancel does, stopping the turn working on it, and mails its requester.
    pub async fn cancel_commission(
        &self,
        id: CommissionId,
        expected: u32,
        reason: &str,
    ) -> Result<Commission, OwnerRefusal> {
        let now = (self.0.options.clock)();
        let reason = format!("{CANCELLED_BY_OWNER}: {reason}");
        let (cancelled, holder) = owned(self.0.ledger()?, move |log| {
            let holder = log.commissions().holder(&id)?;
            let cancelled = log.commissions().cancel(&id, expected, &reason, now)?;
            Ok((cancelled, holder))
        })
        .await?;
        if let Some(holder) = holder {
            self.0.revoke(id, &holder, CANCELLED_BY_OWNER);
        }
        self.0.commissions_changed();
        self.0.report_outcome(&cancelled).await;
        Ok(cancelled)
    }
}

/// Runs the owner's `job` on the history after everything queued before it.
async fn owned<T: Send + 'static>(
    ledger: &HubHistory,
    job: impl FnOnce(&mut MessageLog) -> Result<T, CommissionError> + Send + 'static,
) -> Result<T, OwnerRefusal> {
    let decided = ledger
        .history
        .query(move |log| match job(log) {
            Ok(value) => Ok(Ok(value)),
            Err(error) => OwnerRefusal::of(error).map(Err),
        })
        .await;
    decided.map_err(OwnerRefusal::Unavailable)?
}

/// Fails commissions as their deadlines pass on the hub's clock, for as
/// long as `router` lives. A new deadline wakes it early.
pub(super) fn watch_deadlines<S: MailStore>(router: Weak<Router<S>>) {
    smol::spawn(async move {
        loop {
            let Some(live) = router.upgrade() else {
                return;
            };
            let rearmed = live.deadlines.listen();
            let next = live.expire_commissions().await;
            let until = next.map(|deadline| (live.options.until)(deadline));
            drop(live);
            match until {
                Some(until) => future::or(rearmed, until).await,
                None => rearmed.await,
            }
        }
    })
    .detach();
}

#[cfg(all(test, unix))]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use caudra_automation::event::CommissionOutcome;
    use caudra_config::{InboundPolicy, MessagingConfig};
    use caudra_providers::Message;
    use caudra_storage::StateDir;
    use caudra_storage::agents::{
        AgentBudget, AgentDefinition, ConversationBinding, DEFAULT_MAX_HOPS, Revision, WakeLimits,
    };
    use caudra_storage::chains::{ChainStamp, DAY_MS, LinkRecipient, MailLink, Spend, SpendReport};
    use caudra_storage::id::{AgentId, CommissionId, SessionId};
    use caudra_storage::messages::{
        Approval, CommissionError, CommissionState, DEADLINE_EXCEEDED, HistoryChannel, LEASE_MS,
    };
    use caudra_storage::sessions::StoredPeerControls;
    use event_listener::Event;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::super::commission::{
        CommissionAnswer, CommissionOp, NOT_HELD, RequestedCommission,
    };
    use super::super::super::ledger::picked;
    use super::super::super::mail::{MailFuture, SenderNode};
    use super::super::super::tests::{Recorder, descriptor, directory, observe};
    use super::super::super::{
        Delivery, FinishedCommission, MessageKey, PeerAudience, PeerHost, PeerSession, Route,
        STATUS_HELD, STATUS_QUEUED, SendOrigin, handle_address, lock, message_name, push_roster,
        token, wall_ms,
    };
    use super::super::{
        Budgets, HOP_LIMIT, HOST_LINKED, HubHistory, MailRouter, MailStore, MemoryMailStore,
        RouterOptions, WakeHost, WakeRequest, WakeSender, attach_remote, usd_micros,
    };
    use super::{
        AWAITING_APPROVAL, CANCELLED_BY_OWNER, CANCELLED_BY_REQUESTER, OUTCOME_SENDER,
        OwnerRefusal, REQUESTER_ONLY,
    };

    const HUB_NODE: &str = "hub";
    const NODES: [&str; 2] = ["laptop", "desktop"];
    const REQUESTING: usize = 0;
    const WORKING: usize = 1;
    const REQUESTER: &str = "planner";
    const ASSIGNEE: &str = "builder";
    const TEXT: &str = "Fix the flaky linker step";
    const OTHER_TEXT: &str = "Rewrite the linker";
    const KEY: &str = "linker-fix";
    const RESULT: &str = "Pinned the linker version";
    const EVIDENCE: &str = "commit 4f2c9e1";
    const NOTE: &str = "Bisecting the toolchain";
    const REASON: &str = "No longer needed";
    const CAUSE: &str = "pmsg_brisk-calm-otter";
    const CHAIN: &str = "chn_long";
    const HOLD: &str = "hold";
    const ACCEPT: &str = "accept";
    const DEADLINE_AFTER_MS: u64 = 60_000;
    const HISTORY_PAGE: usize = 64;
    const LISTED: u32 = 10;
    const DAILY_USD: f64 = 1.0;
    const ONE_MAIL: &str = "a commission must mail its outcome to its requester once";
    const ONE_REQUEST: &str = "a replayed key must leave one commission and one request mail";
    const STOPPED: &str = "losing a commission must ask once for the turn working on it to stop";
    const LATE_REPORT: &str = "the hub must refuse a report under a voided lease";
    const NOT_MAILED: &str = "a request awaiting approval must not reach its assignee";
    const REQUESTER_OBSERVES: &str =
        "only the requester must observe how its commission finished, once";

    /// Two instances on machines of their own, linked to one hub whose clock
    /// only the test turns: a requester on one, its assignee on the other.
    struct Fixture {
        _hub_directory: TempDir,
        _directories: [TempDir; 2],
        clock: Arc<AtomicU64>,
        ticked: Arc<Event>,
        hub: MailRouter<MemoryMailStore>,
        hosts: [PeerHost; 2],
        requester: PeerSession,
        assignee: PeerSession,
    }

    impl Fixture {
        async fn new() -> Self {
            let hub_directory = directory();
            let directories = [directory(), directory()];
            let clock = Arc::new(AtomicU64::new(wall_ms()));
            let ticked = Arc::new(Event::new());
            let hub = router(hub_directory.path(), &clock, &ticked);
            let hosts = [REQUESTING, WORKING].map(|machine| {
                PeerHost::unlinked_in(directories[machine].path().to_owned(), Arc::default())
                    .unwrap()
            });
            for machine in [REQUESTING, WORKING] {
                attach_remote(&hub, &hosts[machine], node(machine)).unwrap();
            }
            let requester = named(
                &hosts[REQUESTING],
                directories[REQUESTING].path(),
                REQUESTER,
            )
            .await;
            let assignee = named(&hosts[WORKING], directories[WORKING].path(), ASSIGNEE).await;
            Self {
                _hub_directory: hub_directory,
                _directories: directories,
                clock,
                ticked,
                hub,
                hosts,
                requester,
                assignee,
            }
        }

        fn now(&self) -> u64 {
            self.clock.load(Ordering::Relaxed)
        }

        fn advance(&self, by: u64) {
            self.clock.fetch_add(by, Ordering::Relaxed);
            self.ticked.notify(usize::MAX);
        }

        fn agent(&self, alias: &str) -> AgentId {
            lock(&self.hub.0.state)
                .store
                .pin(alias)
                .unwrap()
                .unwrap()
                .agent
        }

        async fn request(
            &self,
            text: &str,
            deadline_ms: Option<u64>,
        ) -> Result<RequestedCommission, String> {
            self.requester
                .request_commission(&handle_address(ASSIGNEE), text, KEY, deadline_ms)
                .await
        }

        /// A commission the assignee took on and holds the lease of.
        async fn running(&self, deadline_ms: Option<u64>) -> CommissionId {
            let id = self.request(TEXT, deadline_ms).await.unwrap().commission.id;
            next_message(&self.assignee).await;
            let accepted = self.assignee.accept_commission(id).await.unwrap();
            assert_eq!(accepted.state, CommissionState::InProgress);
            id
        }

        /// Messages the hub's history recorded that `matches`.
        async fn recorded(
            &self,
            matches: fn(&caudra_storage::messages::NewMessage) -> bool,
        ) -> usize {
            self.hub
                .0
                .history
                .as_ref()
                .unwrap()
                .history
                .query(|log| log.history(&HistoryChannel::All, None, HISTORY_PAGE))
                .await
                .unwrap()
                .iter()
                .filter(|stored| matches(&stored.message))
                .count()
        }

        /// Makes the assignee's agent one whose definition reads `inbound`,
        /// and persistent with a daily budget when `budget` is.
        fn define(&self, inbound: &str, budget: Option<AgentBudget>) -> AgentId {
            let agent = self.agent(ASSIGNEE);
            let mut state = lock(&self.hub.0.state);
            if budget.is_some() {
                state.store.agents.get_mut(&agent).unwrap().persistent = true;
                state.store.conversations.insert(
                    agent,
                    ConversationBinding {
                        agent,
                        session: SessionId::generate(),
                        generation: 1,
                        bound_ms: wall_ms(),
                    },
                );
            }
            state.store.revisions.insert(
                agent,
                Revision {
                    agent,
                    revision: 1,
                    created_ms: wall_ms(),
                    definition: AgentDefinition {
                        cwd: "/".into(),
                        model: None,
                        profile: None,
                        mode: "build".into(),
                        inbound_policy: inbound.into(),
                        permission_ceiling: "ask".into(),
                        enabled: true,
                        wake: WakeLimits {
                            max_concurrent: 1.try_into().unwrap(),
                            per_hour: 1.try_into().unwrap(),
                        },
                        budget,
                        subscriptions: Default::default(),
                    },
                },
            );
            agent
        }
    }

    fn node(machine: usize) -> SenderNode {
        SenderNode {
            id: NODES[machine].into(),
            label: NODES[machine].into(),
        }
    }

    /// Links `machine` to the hub again once the hub let go of the channel
    /// it cut.
    async fn relink(fixture: &Fixture, machine: usize) {
        loop {
            match attach_remote(&fixture.hub, &fixture.hosts[machine], node(machine)) {
                Err(error) if error == HOST_LINKED => future::yield_now().await,
                linked => return linked.unwrap(),
            }
        }
    }

    /// A hub whose deadlines pass as the test turns `clock`, telling `ticked`.
    fn router(
        directory: &Path,
        clock: &Arc<AtomicU64>,
        ticked: &Arc<Event>,
    ) -> MailRouter<MemoryMailStore> {
        let (now, reached, ticked) = (Arc::clone(clock), Arc::clone(clock), Arc::clone(ticked));
        MailRouter::with_history(
            MemoryMailStore::default(),
            SenderNode {
                id: HUB_NODE.into(),
                label: HUB_NODE.into(),
            },
            RouterOptions {
                clock: Arc::new(move || now.load(Ordering::Relaxed)),
                until: Arc::new(move |deadline| {
                    let (reached, ticked) = (Arc::clone(&reached), Arc::clone(&ticked));
                    Box::pin(async move {
                        loop {
                            let tick = ticked.listen();
                            if reached.load(Ordering::Relaxed) >= deadline {
                                return;
                            }
                            tick.await;
                        }
                    })
                }),
                ..RouterOptions::default()
            },
            HubHistory::open(
                &StateDir::from_path(directory.to_owned()),
                &MessagingConfig::default(),
            )
            .unwrap(),
        )
    }

    /// A session the hub granted `handle`, listed at the hub before this answers.
    async fn named(host: &PeerHost, cwd: &Path, handle: &str) -> PeerSession {
        let descriptor = descriptor(cwd, InboundPolicy::Auto);
        host.reserve_handle(descriptor.session_id, handle)
            .await
            .unwrap();
        let session = host
            .register_with_controls(
                descriptor,
                &MessagingConfig::default(),
                Some(StoredPeerControls {
                    handle: Some(handle.into()),
                    ..StoredPeerControls::default()
                }),
            )
            .unwrap();
        session.claim_handle().unwrap();
        if let Some((link, Some(pushed))) = host.0.mail() {
            push_roster(&Arc::downgrade(&host.0), link.as_ref(), &pushed).await;
        }
        session.commissions(LISTED).await.unwrap();
        session
    }

    async fn next_message(session: &PeerSession) -> Message {
        loop {
            let changed = session.notified();
            if let Some(claim) = session.claim() {
                let message = claim.messages()[0].clone();
                claim.commit();
                return message;
            }
            changed.await;
        }
    }

    /// Waits until `session` no longer holds a lease, then checks it was
    /// asked once to stop the turn, for `reason`.
    async fn lost_once(session: &PeerSession, reason: &str) {
        loop {
            let changed = session.notified();
            if session.held_commission().is_none() {
                break;
            }
            changed.await;
        }
        let notices = session.take_work_notices();
        assert!(
            notices.len() == 1 && notices[0].stop && notices[0].text.contains(reason),
            "{notices:?}"
        );
        assert!(session.take_stop() && !session.take_stop(), "{STOPPED}");
    }

    fn token_of(session: &PeerSession) -> String {
        lock(&session.0.state)
            .work
            .commission
            .as_ref()
            .unwrap()
            .token
            .clone()
    }

    /// Reports completion under `token` as the session would, past its own checks.
    async fn complete_with(
        session: &PeerSession,
        id: CommissionId,
        token: String,
    ) -> Result<(), String> {
        let completing = session.ledger().commission(CommissionOp::Complete {
            commission: id,
            token,
            result: RESULT.into(),
            evidence: Vec::new(),
        });
        picked(completing.await, |_| Some(()))
    }

    #[test]
    fn an_assignee_on_another_machine_completes_and_its_requester_is_mailed_once() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let requested = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(requested.receipt.unwrap().status, STATUS_QUEUED);
            let id = requested.commission.id;
            let request = next_message(&fixture.assignee).await;
            let tag = request.peer_event.unwrap().commission.unwrap();
            assert_eq!((tag.id, tag.outcome), (id.to_string(), None));
            fixture.assignee.accept_commission(id).await.unwrap();
            assert_eq!(fixture.assignee.held_commission(), Some(id));
            let noted = fixture
                .assignee
                .commission_progress(id, NOTE)
                .await
                .unwrap();
            assert_eq!(noted.progress.as_deref(), Some(NOTE));
            let done = fixture
                .assignee
                .complete_commission(id, RESULT, vec![EVIDENCE.into()])
                .await
                .unwrap();
            assert_eq!(done.state, CommissionState::Completed);
            assert_eq!(fixture.assignee.held_commission(), None);
            let outcome = next_message(&fixture.requester).await;
            let event = outcome.peer_event.clone().unwrap();
            assert!(event.external && event.reply_target.is_empty(), "{event:?}");
            let tag = event.commission.unwrap();
            assert_eq!(
                (tag.id, tag.outcome.as_deref()),
                (id.to_string(), Some(CommissionState::Completed.as_str()))
            );
            let shown = format!("{outcome:?}");
            assert!(
                shown.contains(RESULT) && shown.contains(EVIDENCE),
                "{shown}"
            );
            let mailed = fixture
                .recorded(|message| {
                    message.sender.name == OUTCOME_SENDER && !message.sender.external
                })
                .await;
            assert_eq!(mailed, 1, "{ONE_MAIL}");
            let shown = fixture.requester.commission(id).await.unwrap();
            assert_eq!(
                (shown.result.as_deref(), shown.evidence),
                (Some(RESULT), vec![EVIDENCE.to_owned()])
            );
        });
    }

    #[test]
    fn a_replayed_key_answers_its_first_commission_and_another_request_under_it_is_refused() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let first = fixture.request(TEXT, None).await.unwrap();
            let replayed = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(replayed.commission.id, first.commission.id);
            assert_eq!(replayed.receipt, None);
            assert_eq!(
                fixture.requester.commissions(LISTED).await.unwrap().len(),
                1,
                "{ONE_REQUEST}"
            );
            assert_eq!(
                fixture.recorded(|message| message.text == TEXT).await,
                1,
                "{ONE_REQUEST}"
            );
            assert_eq!(
                fixture.request(OTHER_TEXT, None).await.unwrap_err(),
                CommissionError::IdempotencyMismatch.to_string()
            );
        });
    }

    #[test]
    fn only_the_parties_act_and_no_payload_names_who_acts() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let mut forged = {
                let state = lock(&fixture.requester.0.state);
                Delivery {
                    message_id: message_name().unwrap(),
                    issued_ms: wall_ms(),
                    target: handle_address(ASSIGNEE),
                    sender: state.sender(&fixture.requester.0.route, &SendOrigin::Session),
                    text: TEXT.into(),
                    reply_to: None,
                    reply_sender: None,
                    audience: PeerAudience::Direct,
                    cause: None,
                    chain: None,
                    commission: None,
                }
            };
            forged.sender.handle = Some(ASSIGNEE.into());
            let requesting = fixture
                .requester
                .ledger()
                .commission(CommissionOp::Request {
                    target: handle_address(ASSIGNEE),
                    key: KEY.into(),
                    deadline_ms: None,
                    delivery: Box::new(forged),
                });
            let commission = picked(requesting.await, |answer| match answer {
                CommissionAnswer::Requested { commission, .. } => Some(*commission),
                _ => None,
            })
            .unwrap();
            assert_eq!(
                (commission.requester, commission.assignee),
                (fixture.agent(REQUESTER), fixture.agent(ASSIGNEE))
            );
            let id = commission.id;
            let not_assignee = CommissionError::NotAssignee.to_string();
            assert_eq!(
                fixture.requester.accept_commission(id).await.unwrap_err(),
                not_assignee
            );
            let claiming = fixture
                .requester
                .ledger()
                .commission(CommissionOp::Claim { commission: id });
            assert_eq!(
                picked(claiming.await, |_| Some(())).unwrap_err(),
                not_assignee
            );
            assert_eq!(
                fixture
                    .assignee
                    .cancel_commission(id, REASON)
                    .await
                    .unwrap_err(),
                REQUESTER_ONLY
            );
            fixture.assignee.accept_commission(id).await.unwrap();
            assert_eq!(
                fixture
                    .requester
                    .complete_commission(id, RESULT, Vec::new())
                    .await
                    .unwrap_err(),
                NOT_HELD
            );
        });
    }

    #[test]
    fn a_cancel_while_running_voids_the_lease_and_stops_the_turn() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            let token = token_of(&fixture.assignee);
            let cancelled = fixture
                .requester
                .cancel_commission(id, REASON)
                .await
                .unwrap();
            assert_eq!(cancelled.state, CommissionState::Cancelled);
            lost_once(&fixture.assignee, CANCELLED_BY_REQUESTER).await;
            assert!(
                complete_with(&fixture.assignee, id, token).await.is_err(),
                "{LATE_REPORT}"
            );
            assert_eq!(
                fixture
                    .assignee
                    .complete_commission(id, RESULT, Vec::new())
                    .await
                    .unwrap_err(),
                NOT_HELD
            );
        });
    }

    #[test]
    fn a_passed_deadline_fails_the_commission_and_mails_its_requester_without_a_sweep() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let id = fixture
                .running(Some(fixture.now() + DEADLINE_AFTER_MS))
                .await;
            fixture.advance(DEADLINE_AFTER_MS);
            let outcome = next_message(&fixture.requester).await;
            let tag = outcome.peer_event.clone().unwrap().commission.unwrap();
            assert_eq!(
                tag.outcome.as_deref(),
                Some(CommissionState::Failed.as_str())
            );
            lost_once(&fixture.assignee, DEADLINE_EXCEEDED).await;
            let failed = fixture.requester.commission(id).await.unwrap();
            assert_eq!(
                (failed.state, failed.reason.as_deref()),
                (CommissionState::Failed, Some(DEADLINE_EXCEEDED))
            );
        });
    }

    #[test_case(None; "completed")]
    #[test_case(Some(DEADLINE_AFTER_MS); "deadline_exceeded")]
    fn only_the_requester_observes_how_its_commission_finished(deadline_after: Option<u64>) {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let requested = observe(&fixture.requester, Recorder::default());
            let assigned = observe(&fixture.assignee, Recorder::default());
            let id = fixture
                .running(deadline_after.map(|after| fixture.now() + after))
                .await;
            let (state, result, evidence, reason) = match deadline_after {
                Some(after) => {
                    fixture.advance(after);
                    (
                        CommissionOutcome::DeadlineExceeded,
                        None,
                        Vec::new(),
                        Some(DEADLINE_EXCEEDED.to_owned()),
                    )
                }
                None => {
                    fixture
                        .assignee
                        .complete_commission(id, RESULT, vec![EVIDENCE.into()])
                        .await
                        .unwrap();
                    (
                        CommissionOutcome::Completed,
                        Some(RESULT.to_owned()),
                        vec![EVIDENCE.to_owned()],
                        None,
                    )
                }
            };
            next_message(&fixture.requester).await;
            let chain = fixture.requester.commission(id).await.unwrap().chain;

            let finished: Vec<FinishedCommission> = requested
                .seen()
                .into_iter()
                .filter_map(|message| message.commission.map(|finished| *finished))
                .collect();
            assert_eq!(
                finished,
                [FinishedCommission {
                    id,
                    state,
                    assignee: Some(handle_address(ASSIGNEE)),
                    result,
                    evidence,
                    reason,
                    chain: chain.map(|stamp| stamp.chain_id),
                }],
                "{REQUESTER_OBSERVES}"
            );
            let request = assigned.seen();
            assert!(
                !request.is_empty() && request.iter().all(|message| message.commission.is_none()),
                "{REQUESTER_OBSERVES}"
            );
        });
    }

    #[test]
    fn a_completion_after_a_partition_longer_than_the_lease_is_refused() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            let token = token_of(&fixture.assignee);
            lock(&fixture.hosts[WORKING].0.mail).take();
            assert!(fixture.assignee.renew_commission(&token).await);
            fixture.advance(2 * LEASE_MS);
            relink(&fixture, WORKING).await;
            assert!(!fixture.assignee.renew_commission(&token).await);
            assert_eq!(fixture.assignee.held_commission(), None);
            assert!(fixture.assignee.take_stop(), "{STOPPED}");
            assert!(
                complete_with(&fixture.assignee, id, token).await.is_err(),
                "{LATE_REPORT}"
            );
        });
    }

    #[test]
    fn a_request_past_its_assignees_hops_is_refused_and_records_nothing() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let sender_route = Route {
                host: token().unwrap(),
                session: SessionId::generate(),
                generation: token().unwrap(),
            }
            .target();
            let now = fixture.now();
            lock(&fixture.hub.0.state)
                .store
                .link(&MailLink {
                    recipient: LinkRecipient::Session(fixture.requester.session_id().to_string()),
                    sender_route: sender_route.clone(),
                    message_id: CAUSE.into(),
                    stamp: ChainStamp {
                        chain_id: CHAIN.into(),
                        hop: DEFAULT_MAX_HOPS,
                    },
                    created_ms: now,
                })
                .unwrap();
            lock(&fixture.requester.0.state).cause = Some(MessageKey {
                sender_route,
                message_id: CAUSE.into(),
            });
            assert_eq!(fixture.request(TEXT, None).await.unwrap_err(), HOP_LIMIT);
            assert!(
                fixture
                    .requester
                    .commissions(LISTED)
                    .await
                    .unwrap()
                    .is_empty()
            );
        });
    }

    #[test]
    fn a_request_awaiting_its_owners_approval_waits_at_the_hub_and_cannot_be_claimed() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            fixture.define(HOLD, None);
            let requested = fixture.request(TEXT, None).await.unwrap();
            let receipt = requested.receipt.unwrap();
            assert_eq!(
                (receipt.status.as_str(), receipt.reason.as_deref()),
                (STATUS_HELD, Some(AWAITING_APPROVAL))
            );
            assert!(fixture.assignee.claim().is_none(), "{NOT_MAILED}");
            let id = requested.commission.id;
            assert_eq!(
                fixture.assignee.accept_commission(id).await.unwrap_err(),
                CommissionError::ApprovalPending.to_string()
            );
            let claiming = fixture
                .assignee
                .ledger()
                .commission(CommissionOp::Claim { commission: id });
            assert!(picked(claiming.await, |_| Some(())).is_err());
            let waiting = fixture.requester.commission(id).await.unwrap();
            assert_eq!(
                (waiting.state, waiting.approval),
                (CommissionState::Requested, Approval::Pending)
            );
        });
    }

    #[test]
    fn an_approved_request_reaches_its_holding_assignee_who_then_claims_it() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            fixture.define(HOLD, None);
            fixture.assignee.set_inbound(InboundPolicy::Hold).unwrap();
            let waiting = fixture.request(TEXT, None).await.unwrap().commission;
            let stale = fixture
                .hub
                .approve_commission(waiting.id, waiting.revision - 1)
                .await
                .unwrap_err();
            assert!(matches!(stale, OwnerRefusal::Stale { .. }), "{stale:?}");

            let approved = fixture
                .hub
                .approve_commission(waiting.id, waiting.revision)
                .await
                .unwrap();

            assert_eq!(
                (approved.state, approved.approval),
                (CommissionState::Requested, Approval::Approved)
            );
            let request = next_message(&fixture.assignee).await;
            let tag = request.peer_event.unwrap().commission.unwrap();
            assert_eq!(tag.id, waiting.id.to_string());
            let claimed = fixture
                .assignee
                .accept_commission(waiting.id)
                .await
                .unwrap();
            assert_eq!(claimed.state, CommissionState::InProgress);
        });
    }

    #[test]
    fn a_rejected_request_declines_and_mails_its_requester_once() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            fixture.define(HOLD, None);
            let waiting = fixture.request(TEXT, None).await.unwrap().commission;

            let rejected = fixture
                .hub
                .reject_commission(waiting.id, waiting.revision, REASON.into())
                .await
                .unwrap();

            assert_eq!(
                (rejected.state, rejected.approval),
                (CommissionState::Declined, Approval::Rejected)
            );
            let outcome = next_message(&fixture.requester).await;
            let tag = outcome.peer_event.unwrap().commission.unwrap();
            assert_eq!(
                tag.outcome.as_deref(),
                Some(CommissionState::Declined.as_str())
            );
            let mailed = fixture
                .recorded(|message| message.sender.name == OUTCOME_SENDER)
                .await;
            assert_eq!(mailed, 1, "{ONE_MAIL}");
            assert!(fixture.assignee.claim().is_none(), "{NOT_MAILED}");
        });
    }

    #[test]
    fn an_owners_cancel_while_running_voids_the_lease_stops_the_turn_and_mails_the_requester() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            let token = token_of(&fixture.assignee);
            let running = fixture.hub.commission(id).await.unwrap().commission;

            let cancelled = fixture
                .hub
                .cancel_commission(id, running.revision, REASON)
                .await
                .unwrap();

            assert_eq!(cancelled.state, CommissionState::Cancelled);
            assert_eq!(
                cancelled.reason,
                Some(format!("{CANCELLED_BY_OWNER}: {REASON}"))
            );
            lost_once(&fixture.assignee, CANCELLED_BY_OWNER).await;
            assert!(
                complete_with(&fixture.assignee, id, token).await.is_err(),
                "{LATE_REPORT}"
            );
            let outcome = next_message(&fixture.requester).await;
            let tag = outcome.peer_event.unwrap().commission.unwrap();
            assert_eq!(
                tag.outcome.as_deref(),
                Some(CommissionState::Cancelled.as_str())
            );
        });
    }

    struct WakeProbe(flume::Sender<AgentId>);

    impl WakeHost for WakeProbe {
        fn wake<'a>(
            &'a self,
            agent: &'a AgentId,
            _: &'a Revision,
            _: Option<&'a ConversationBinding>,
            _: &'a WakeSender,
        ) -> MailFuture<'a, WakeRequest> {
            Box::pin(async move {
                let _ = self.0.send(*agent);
                WakeRequest::Started
            })
        }
    }

    #[test]
    fn an_offline_persistent_assignee_wakes_for_a_request_only_once_its_budget_allows() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            fixture.assignee.close();
            let budget = AgentBudget {
                daily_usd: Some(DAILY_USD),
                ..AgentBudget::default()
            };
            let agent = fixture.define(ACCEPT, Some(budget));
            let now = fixture.now();
            lock(&fixture.hub.0.state)
                .store
                .report(
                    &SpendReport {
                        turn_key: token().unwrap(),
                        agent: Some(agent),
                        chain_id: None,
                        spend: Spend {
                            micros: usd_micros(DAILY_USD),
                            turns: 1,
                        },
                    },
                    now,
                )
                .unwrap();
            let (woken, wakes) = flume::unbounded();
            fixture.hub.set_wake_host(
                Arc::new(WakeProbe(woken)),
                Some(Arc::new(Budgets::default())),
            );
            let requested = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(requested.receipt.unwrap().status, STATUS_QUEUED);
            let pin = lock(&fixture.hub.0.state)
                .store
                .pin(ASSIGNEE)
                .unwrap()
                .unwrap();
            assert!(!fixture.hub.0.request_wake(&pin).await);
            assert!(wakes.is_empty());
            fixture.advance(DAY_MS - fixture.now() % DAY_MS);
            fixture.hub.0.request_wake(&pin).await;
            assert_eq!(wakes.recv_async().await, Ok(agent));
        });
    }
}
