//! Commissions on the node: what a session asks of the hub, which runs every
//! commission on its own clock, and the lease a session holds while it works
//! on one. The hub names the agent acting from the session's attested route,
//! never from anything an operation carries.

use std::slice;
use std::sync::{Arc, Weak};

use caudra_hooks::event::CommissionOutcome;
use caudra_providers::PeerCommission;
use caudra_storage::commission_spans::SpanKind;
use caudra_storage::id::{AgentId, CommissionId};
use caudra_storage::messages::{
    Commission, CommissionNote, CommissionState, DEADLINE_EXCEEDED, ReportKind,
};
use serde::{Deserialize, Serialize};
use smol::Timer;
use tracing::warn;

use super::hub::{NO_AGENT, NOT_ATTESTED};
use super::ledger::{LedgerFailure, UNEXPECTED_ANSWER, picked};
use super::mail::{MailFrame, fit_list};
use super::observe::FinishedCommission;
use super::work::HEARTBEAT;
use super::{
    Delivery, HANDLE_PREFIX, PeerAudience, PeerHost, PeerSession, Route, SendOrigin, SendReceipt,
    SessionInner, check_text, handle_address, lock, message_name, parse_handle_address,
    push_roster, wall_ms,
};

/// The most commissions one list answers with.
pub const MAX_LISTED_COMMISSIONS: u32 = 50;
pub const NOT_HELD: &str =
    "This session holds no lease on that commission; accept it first, or it was lost";
pub const ANOTHER_HELD: &str =
    "This session already works on another commission; finish or fail it first";
pub const NAMED_TARGET: &str = "A commission goes to an agent's @name";
pub const INTERRUPT_DOWNGRADED: &str = "The commission is accepted but not in progress, so the \
     interrupt went out as plain guidance";

/// What the hub attests about the commission a message carries: a request
/// its assignee may take on, with `report`, a report its assignee sent the
/// requester, with `guidance`, guidance for its assignee, or with
/// `outcome`, how a commission its requester asked for finished. Only the
/// hub sets it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommissionTag {
    pub id: CommissionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<CommissionState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<ReportKind>,
    /// The hub's owner approved the request, which the assignee's policy
    /// would otherwise hold for that approval.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub approved: bool,
    /// How it finished, on outcome mail only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish: Option<Box<CommissionFinish>>,
    /// Guidance on it for its assignee, on guidance mail only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<GuidanceTag>,
}

/// Who sent guidance on a commission, as the hub attests it. Only the hub
/// sets it, so no node can pass its own mail off as the owner's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GuidanceFrom {
    Requester,
    /// The hub's owner, through its own interface, which no agent reaches.
    Owner,
}

impl GuidanceFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Requester => "requester",
            Self::Owner => "owner",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GuidanceTag {
    pub from: GuidanceFrom,
    /// It stops the step the assignee's turn works on once admitted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupt: bool,
}

/// What the hub attests about a finished commission to its requester. The
/// result, evidence and reason are the assignee's or the owner's own words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommissionFinish {
    /// The alias the assignee holds, unless it holds none any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chain: Option<String>,
    /// Guidance its assignee never confirmed it read, which the hub took
    /// back as the commission finished.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unread_guidance: u32,
}

fn is_zero(count: &u32) -> bool {
    *count == 0
}

impl CommissionTag {
    pub(super) fn origin(&self) -> Box<PeerCommission> {
        Box::new(PeerCommission {
            id: self.id.to_string(),
            deadline_ms: self.deadline_ms,
            outcome: self.outcome.map(|state| state.as_str().to_owned()),
            report: self.report.map(|kind| kind.as_str().to_owned()),
            guidance: self
                .guidance
                .map(|guidance| guidance.from.as_str().to_owned()),
        })
    }

    /// Whether the hub relays it from the commission's own route, where
    /// nothing listens, so nothing can reply to it: a report or an outcome
    /// for the requester, or guidance for the assignee.
    pub(super) fn relayed(&self) -> bool {
        self.outcome.is_some() || self.report.is_some() || self.guidance.is_some()
    }

    /// Whether it is guidance the owner of the hub sent, which skips screening.
    pub(super) fn owner_sent(&self) -> bool {
        self.guidance
            .is_some_and(|guidance| guidance.from == GuidanceFrom::Owner)
    }

    /// Whether it is guidance that stops the turn working on commission `id`.
    pub(super) fn interrupts(&self, id: CommissionId) -> bool {
        self.id == id && self.guidance.is_some_and(|guidance| guidance.interrupt)
    }

    /// Whether a newer report replaces it while no turn took it in.
    pub(super) fn superseded_by(&self, newer: &Self) -> bool {
        self.id == newer.id
            && self.report == Some(ReportKind::Progress)
            && newer.report == Some(ReportKind::Progress)
    }

    /// Whether it is the hub's outcome mail for a finished commission.
    pub(super) fn is_outcome(&self) -> bool {
        self.outcome.is_some_and(CommissionState::is_finished)
    }

    /// How the commission finished, when this is the hub's outcome mail. The hub fails a
    /// commission past its deadline with [`DEADLINE_EXCEEDED`] as its reason.
    pub(super) fn finished(&self) -> Option<Box<FinishedCommission>> {
        let finish = self.finish.as_deref()?.clone();
        let state = match self.outcome? {
            CommissionState::Completed => CommissionOutcome::Completed,
            CommissionState::Failed if finish.reason.as_deref() == Some(DEADLINE_EXCEEDED) => {
                CommissionOutcome::DeadlineExceeded
            }
            CommissionState::Failed => CommissionOutcome::Failed,
            CommissionState::Declined => CommissionOutcome::Declined,
            CommissionState::Cancelled => CommissionOutcome::Cancelled,
            CommissionState::Requested
            | CommissionState::Accepted
            | CommissionState::InProgress => {
                return None;
            }
        };
        Some(Box::new(FinishedCommission {
            id: self.id,
            state,
            assignee: finish.assignee.as_deref().map(handle_address),
            result: finish.result,
            evidence: finish.evidence,
            reason: finish.reason,
            chain: finish.chain,
        }))
    }
}

/// An operation on the hub's commissions, for the agent of the session the
/// frame's route names.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommissionOp {
    /// Asks the agent `target` names, `@alias` or `@alias#agt_...`, for the
    /// work `delivery` describes. The same `key` with the same request
    /// answers the first commission without mailing it again.
    Request {
        target: String,
        key: String,
        deadline_ms: Option<u64>,
        delivery: Box<Delivery>,
    },
    Show {
        commission: CommissionId,
    },
    /// The agent's commissions as requester or assignee, newest change first.
    List {
        limit: u32,
    },
    /// The commissions the agent requested, newest first, after `before`.
    Page {
        before: Option<CommissionId>,
        limit: u32,
    },
    Accept {
        commission: CommissionId,
    },
    Decline {
        commission: CommissionId,
        reason: String,
    },
    /// Leases an accepted commission to the session.
    Claim {
        commission: CommissionId,
    },
    Renew {
        commission: CommissionId,
        token: String,
    },
    /// Mails the requester a report under the lease `token` holds.
    Progress {
        commission: CommissionId,
        token: String,
        kind: ReportKind,
        note: String,
    },
    Complete {
        commission: CommissionId,
        token: String,
        result: String,
        evidence: Vec<String>,
    },
    Fail {
        commission: CommissionId,
        token: String,
        reason: String,
    },
    Cancel {
        commission: CommissionId,
        reason: String,
    },
    /// Mails the assignee of a commission the agent requested guidance,
    /// which may `interrupt` the step its turn works on.
    Guide {
        commission: CommissionId,
        text: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        interrupt: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case", deny_unknown_fields)]
pub enum CommissionAnswer {
    /// `receipt` is the request mail's, absent when the key replayed an
    /// earlier request. `alias` is the messaging name the hub gave the
    /// requesting session, which held none, so the outcome reaches it.
    Requested {
        commission: Box<Commission>,
        receipt: Option<SendReceipt>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alias: Option<String>,
    },
    Commission {
        commission: Box<Commission>,
    },
    /// A commission with its latest reports, oldest first.
    Shown {
        commission: Box<Commission>,
        notes: Vec<CommissionNote>,
    },
    /// `cut` once the oldest were left out to fit a frame.
    Commissions {
        commissions: Vec<Commission>,
        cut: bool,
    },
    /// `next` continues after the last commission when more follow.
    Paged {
        commissions: Vec<Commission>,
        next: Option<CommissionId>,
    },
    Claimed {
        commission: Box<Commission>,
        token: String,
        until_ms: u64,
    },
    Renewed {
        until_ms: u64,
    },
    /// Guidance the hub noted and queued for the assignee.
    Guided {
        commission: Box<Commission>,
        note: Box<CommissionNote>,
        receipt: SendReceipt,
    },
}

impl CommissionAnswer {
    pub(super) fn commissions_mut(&mut self) -> &mut [Commission] {
        match self {
            Self::Requested { commission, .. }
            | Self::Commission { commission }
            | Self::Shown { commission, .. }
            | Self::Claimed { commission, .. }
            | Self::Guided { commission, .. } => slice::from_mut(commission.as_mut()),
            Self::Commissions { commissions, .. } | Self::Paged { commissions, .. } => commissions,
            Self::Renewed { .. } => &mut [],
        }
    }

    /// Leaves the oldest commissions out until the answer to call `id` fits one frame.
    pub(super) fn fit(&mut self, id: u64) {
        let frame = |answer| MailFrame::Commissioned {
            id,
            result: Ok(Box::new(answer)),
        };
        match self {
            Self::Commissions { commissions, cut } => {
                let total = commissions.len();
                fit_list(commissions, |commissions| {
                    frame(Self::Commissions {
                        commissions,
                        cut: true,
                    })
                });
                *cut |= commissions.len() < total;
            }
            Self::Paged { commissions, next } => {
                let total = commissions.len();
                let last = commissions.last().map(|commission| commission.id);
                fit_list(commissions, |commissions| {
                    frame(Self::Paged {
                        commissions,
                        next: last,
                    })
                });
                if commissions.len() < total {
                    *next = commissions.last().map(|commission| commission.id);
                }
            }
            _ => {}
        }
    }
}

/// A commission request and what became of its mail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestedCommission {
    pub commission: Commission,
    /// `None` when the key replayed an earlier request.
    pub receipt: Option<SendReceipt>,
    /// The messaging name the hub gave this session for the request.
    pub alias: Option<String>,
}

/// Guidance the hub noted on a commission and queued for its assignee.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuidedCommission {
    pub commission: Commission,
    pub note: CommissionNote,
    pub receipt: SendReceipt,
}

/// The commission a session holds the lease on.
pub(super) struct OwnedCommission {
    pub(super) id: CommissionId,
    pub(super) token: String,
    lease_until_ms: u64,
    /// The hub's count of the claim, which the session's markers carry.
    pub(super) attempt: u32,
    /// A turn on it ended since the session last marked it.
    pub(super) idle: bool,
}

#[cfg(all(test, unix))]
impl OwnedCommission {
    /// A lease on `id` that never lapses.
    pub(super) fn held(id: CommissionId) -> Self {
        Self {
            id,
            token: String::new(),
            lease_until_ms: u64::MAX,
            attempt: 1,
            idle: false,
        }
    }
}

/// Why [`PeerSession::awaited_commission`] read nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommissionRead {
    /// The hub could not answer, or did not know this session yet, as before a restarted
    /// session registered again: a later read may get through.
    Lost(String),
    /// The hub refused the read, as for a commission it does not know or this session's agent
    /// is no party to, or cannot serve it, as when it keeps no history or its storage failed.
    Refused(String),
}

impl CommissionRead {
    pub fn into_reason(self) -> String {
        match self {
            Self::Lost(reason) | Self::Refused(reason) => reason,
        }
    }
}

fn commission_of(answer: CommissionAnswer) -> Option<Commission> {
    match answer {
        CommissionAnswer::Commission { commission } => Some(*commission),
        _ => None,
    }
}

impl PeerSession {
    /// Asks the agent `target` names for the work `text` describes, under
    /// the idempotency `key`, due by the hub's `deadline_ms` if given.
    pub async fn request_commission(
        &self,
        target: &str,
        text: &str,
        key: &str,
        deadline_ms: Option<u64>,
    ) -> Result<RequestedCommission, String> {
        let target = target
            .strip_prefix(HANDLE_PREFIX)
            .ok_or(NAMED_TARGET)
            .and_then(|_| parse_handle_address(target).map_err(|_| NAMED_TARGET))
            .map(|target| handle_address(&target))?;
        check_text(text)?;
        let request = {
            let state = lock(&self.0.state);
            state
                .ensure_can_send(&SendOrigin::Session)
                .map_err(|failure| failure.reason)?;
            let delivery = Delivery {
                message_id: message_name()?,
                issued_ms: wall_ms(),
                target: target.clone(),
                sender: state.sender(&self.0.route, &SendOrigin::Session),
                text: text.to_owned(),
                reply_to: None,
                reply_sender: None,
                audience: PeerAudience::Direct,
                cause: state.cause.clone(),
                chain: None,
                commission: None,
                thread: None,
                quiet: false,
            };
            CommissionOp::Request {
                target,
                key: key.to_owned(),
                deadline_ms,
                delivery: Box::new(delivery),
            }
        };
        if let Some((link, Some(pushed))) = self.0.host.mail() {
            push_roster(&Arc::downgrade(&self.0.host), link.as_ref(), &pushed).await;
        }
        let requesting = self.ledger().commission(request);
        let requested = picked(requesting.await, |answer| match answer {
            CommissionAnswer::Requested {
                commission,
                receipt,
                alias,
            } => Some(RequestedCommission {
                commission: *commission,
                receipt,
                alias,
            }),
            _ => None,
        })?;
        if let Some(alias) = &requested.alias {
            self.answer_to(alias)?;
        }
        Ok(requested)
    }

    pub async fn commission(&self, id: CommissionId) -> Result<Commission, String> {
        self.awaited_commission(id)
            .await
            .map_err(CommissionRead::into_reason)
    }

    /// Commission `id` for a wait that outlasts the hub link, telling a read a later one may
    /// get past from a refusal.
    pub async fn awaited_commission(&self, id: CommissionId) -> Result<Commission, CommissionRead> {
        self.shown_commission(id)
            .await
            .map(|(commission, _)| commission)
    }

    /// Commission `id` with its latest reports, oldest first.
    pub async fn shown_commission(
        &self,
        id: CommissionId,
    ) -> Result<(Commission, Vec<CommissionNote>), CommissionRead> {
        let showing = self
            .ledger()
            .commission(CommissionOp::Show { commission: id });
        match showing.await {
            Ok(CommissionAnswer::Shown { commission, notes }) => Ok((*commission, notes)),
            Ok(_) => Err(CommissionRead::Refused(UNEXPECTED_ANSWER.into())),
            Err(LedgerFailure::Unavailable { reason }) => Err(CommissionRead::Lost(reason)),
            Err(LedgerFailure::Refused { reason })
                if [NO_AGENT, NOT_ATTESTED].contains(&reason.as_str()) =>
            {
                Err(CommissionRead::Lost(reason))
            }
            Err(LedgerFailure::Refused { reason } | LedgerFailure::Failed { reason }) => {
                Err(CommissionRead::Refused(reason))
            }
        }
    }

    /// The commissions this session's agent requested or is assigned, most
    /// recently changed first.
    pub async fn commissions(&self, limit: u32) -> Result<Vec<Commission>, String> {
        let listing = self.ledger().commission(CommissionOp::List {
            limit: limit.min(MAX_LISTED_COMMISSIONS),
        });
        picked(listing.await, |answer| match answer {
            CommissionAnswer::Commissions { commissions, .. } => Some(commissions),
            _ => None,
        })
    }

    /// Up to `limit` commissions this session's agent requested, newest first,
    /// after `before`, and the `before` of the page that follows.
    pub async fn requested_commissions(
        &self,
        before: Option<CommissionId>,
        limit: u32,
    ) -> Result<(Vec<Commission>, Option<CommissionId>), String> {
        let paging = self.ledger().commission(CommissionOp::Page {
            before,
            limit: limit.min(MAX_LISTED_COMMISSIONS),
        });
        picked(paging.await, |answer| match answer {
            CommissionAnswer::Paged { commissions, next } => Some((commissions, next)),
            _ => None,
        })
    }

    /// Accepts commission `id`, unless it was accepted already, and leases it
    /// to this session, renewing the lease until the session reports an
    /// outcome, loses it, or closes.
    pub async fn accept_commission(&self, id: CommissionId) -> Result<Commission, String> {
        {
            let state = lock(&self.0.state);
            state.ensure_open()?;
            if state
                .work
                .commission
                .as_ref()
                .is_some_and(|owned| owned.id != id)
            {
                return Err(ANOTHER_HELD.into());
            }
        }
        if self.commission(id).await?.state == CommissionState::Requested {
            let accepting = self
                .ledger()
                .commission(CommissionOp::Accept { commission: id });
            picked(accepting.await, commission_of)?;
        }
        let claiming = self
            .ledger()
            .commission(CommissionOp::Claim { commission: id });
        let (commission, token, until_ms) = picked(claiming.await, |answer| match answer {
            CommissionAnswer::Claimed {
                commission,
                token,
                until_ms,
            } => Some((*commission, token, until_ms)),
            _ => None,
        })?;
        let attempt = commission.live.as_ref().map_or(1, |live| live.attempt);
        lock(&self.0.state).work.commission = Some(OwnedCommission {
            id,
            token: token.clone(),
            lease_until_ms: until_ms,
            attempt,
            idle: false,
        });
        self.0.mark_commission(id, attempt, SpanKind::Claim);
        heartbeat(Arc::downgrade(&self.0), token);
        self.0.host.changed.notify(usize::MAX);
        Ok(commission)
    }

    pub async fn decline_commission(
        &self,
        id: CommissionId,
        reason: &str,
    ) -> Result<Commission, String> {
        let declining = self.ledger().commission(CommissionOp::Decline {
            commission: id,
            reason: reason.to_owned(),
        });
        picked(declining.await, commission_of)
    }

    /// Mails the requester of the commission this session holds a report,
    /// which wakes it.
    pub async fn report_commission(
        &self,
        id: CommissionId,
        kind: ReportKind,
        note: &str,
    ) -> Result<Commission, String> {
        let token = self.held_token(id)?;
        let reporting = self.ledger().commission(CommissionOp::Progress {
            commission: id,
            token,
            kind,
            note: note.to_owned(),
        });
        picked(reporting.await, commission_of)
    }

    pub async fn complete_commission(
        &self,
        id: CommissionId,
        result: &str,
        evidence: Vec<String>,
    ) -> Result<Commission, String> {
        let token = self.held_token(id)?;
        let completing = self.ledger().commission(CommissionOp::Complete {
            commission: id,
            token: token.clone(),
            result: result.to_owned(),
            evidence,
        });
        self.finished(&token, completing.await)
    }

    pub async fn fail_commission(
        &self,
        id: CommissionId,
        reason: &str,
    ) -> Result<Commission, String> {
        let token = self.held_token(id)?;
        let failing = self.ledger().commission(CommissionOp::Fail {
            commission: id,
            token: token.clone(),
            reason: reason.to_owned(),
        });
        self.finished(&token, failing.await)
    }

    /// Cancels a commission this session's agent requested. The hub voids
    /// the assignee's lease at once and stops the turn working on it.
    pub async fn cancel_commission(
        &self,
        id: CommissionId,
        reason: &str,
    ) -> Result<Commission, String> {
        let cancelling = self.ledger().commission(CommissionOp::Cancel {
            commission: id,
            reason: reason.to_owned(),
        });
        picked(cancelling.await, commission_of)
    }

    /// Mails the assignee of commission `id`, which this session's agent
    /// requested, guidance `text`, which `interrupt`s the step its turn works
    /// on while the commission is in progress.
    pub async fn guide_commission(
        &self,
        id: CommissionId,
        text: &str,
        interrupt: bool,
    ) -> Result<GuidedCommission, String> {
        let guiding = self.ledger().commission(CommissionOp::Guide {
            commission: id,
            text: text.to_owned(),
            interrupt,
        });
        picked(guiding.await, |answer| match answer {
            CommissionAnswer::Guided {
                commission,
                note,
                receipt,
            } => Some(GuidedCommission {
                commission: *commission,
                note: *note,
                receipt,
            }),
            _ => None,
        })
    }

    /// The commission this session holds the lease on.
    pub fn held_commission(&self) -> Option<CommissionId> {
        lock(&self.0.state)
            .work
            .commission
            .as_ref()
            .map(|owned| owned.id)
    }

    fn held_token(&self, id: CommissionId) -> Result<String, String> {
        let state = lock(&self.0.state);
        state.ensure_open()?;
        state
            .work
            .commission
            .as_ref()
            .filter(|owned| owned.id == id)
            .map(|owned| owned.token.clone())
            .ok_or_else(|| NOT_HELD.into())
    }

    /// Lets go of the lease `token` once the hub settled the commission or
    /// refused the report for good.
    fn finished(
        &self,
        token: &str,
        answer: Result<CommissionAnswer, LedgerFailure>,
    ) -> Result<Commission, String> {
        if !matches!(
            answer,
            Err(LedgerFailure::Unavailable { .. } | LedgerFailure::Failed { .. })
        ) {
            let mut state = lock(&self.0.state);
            if let Some(owned) = state.work.commission.take_if(|owned| owned.token == token) {
                self.0.drop_guidance(&mut state, owned.id);
                drop(state);
                self.0
                    .mark_commission(owned.id, owned.attempt, SpanKind::Finish);
                self.0.host.changed.notify(usize::MAX);
            }
        }
        picked(answer, commission_of)
    }

    /// Extends the lease `token` holds. False once this registration closed
    /// or no longer holds it, which ends its heartbeat.
    pub(super) async fn renew_commission(&self, token: &str) -> bool {
        let id = {
            let state = lock(&self.0.state);
            match &state.work.commission {
                Some(owned) if state.open && owned.token == token => owned.id,
                _ => return false,
            }
        };
        let renewal = self
            .ledger()
            .commission(CommissionOp::Renew {
                commission: id,
                token: token.to_owned(),
            })
            .await;
        let mut state = lock(&self.0.state);
        let Some(owned) = state
            .work
            .commission
            .as_mut()
            .filter(|owned| owned.token == token)
        else {
            return false;
        };
        let lost = match renewal {
            Ok(CommissionAnswer::Renewed { until_ms }) => {
                owned.lease_until_ms = until_ms;
                return true;
            }
            Err(LedgerFailure::Unavailable { reason } | LedgerFailure::Failed { reason })
                if wall_ms() < owned.lease_until_ms =>
            {
                warn!(%reason, %id, "renewing a commission lease failed");
                return true;
            }
            Err(failure) => failure.reason(),
            Ok(_) => UNEXPECTED_ANSWER.into(),
        };
        drop(state);
        self.lose_commission(id, &lost);
        false
    }

    /// Drops the lease on commission `id`, if this session holds it, and
    /// asks the turn working on it to stop.
    pub(super) fn lose_commission(&self, id: CommissionId, reason: &str) {
        let mut state = lock(&self.0.state);
        let Some(owned) = state.work.commission.take_if(|owned| owned.id == id) else {
            return;
        };
        self.0.drop_guidance(&mut state, id);
        state.work.notify(
            format!("Lost commission {id}: {reason}. Stopping the turn working on it."),
            true,
        );
        drop(state);
        self.0.mark_commission(id, owned.attempt, SpanKind::Revoke);
        self.0.host.changed.notify(usize::MAX);
    }
}

impl PeerHost {
    /// The hub took commission `id` back from the session `route` names.
    pub(super) fn revoke_commission(&self, route: &str, id: CommissionId, reason: &str) {
        let Ok(route) = Route::parse(route) else {
            return;
        };
        if let Ok(session) = self.registered(route.session) {
            session.lose_commission(id, reason);
        }
    }
}

/// Renews the lease `token` holds while `session` holds it.
fn heartbeat(session: Weak<SessionInner>, token: String) {
    smol::spawn(async move {
        loop {
            Timer::after(HEARTBEAT).await;
            let Some(session) = session.upgrade() else {
                return;
            };
            if !PeerSession(session).renew_commission(&token).await {
                return;
            }
        }
    })
    .detach();
}

/// The agent-qualified address of `alias`, which reaches only `agent`.
pub(super) fn agent_address(alias: &str, agent: &AgentId) -> String {
    format!("{}#{agent}", handle_address(alias))
}
