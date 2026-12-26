//! The hub's side of commissions: it runs every [`CommissionOp`] on its
//! history, the one writer, on its own clock, for the agent whose alias the
//! hub granted the calling session. It mails a request to its assignee and
//! an outcome to its requester through the durable queue, fails what passes
//! its deadline, and takes a lease back from the session holding it.

use std::sync::{Arc, Weak};

use caudra_providers::PeerAudience;
use caudra_storage::agents::Resolution;
use caudra_storage::chains::{ChainStamp, LINK_RETENTION_MS, LinkRecipient};
use caudra_storage::id::{AgentId, CommissionId, SpaceId};
use caudra_storage::messages::{
    Approval, Commission, CommissionError, CommissionNote, CommissionPage, CommissionQuery,
    CommissionState, DEADLINE_EXCEEDED, DeliveryRecord, KeptRequest, ListedCommission,
    MAX_SHOWN_NOTES, MessageLog, MessageLogError, MessageRecipient, NewCommission, NewGuidance,
    NewReport, PENDING, Placement, Replay, ReportKind, Requested, StoredMessage, Worker,
    request_digest,
};
use caudra_storage::sessions::PermissionMode;
use caudra_storage::spaces::{Access, ItemKind, scoped, split_scoped};
use futures_lite::future;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tracing::warn;

use super::super::commission::{
    CommissionAnswer, CommissionFinish, CommissionOp, CommissionTag, GuidanceFrom, GuidanceTag,
    INTERRUPT_DOWNGRADED, agent_address,
};
use super::super::ledger::LedgerFailure;
use super::super::mail::{MailError, MailFrame, SenderNode};
use super::super::script::script_session;
use super::super::{
    Delivery, HANDLE_PREFIX, INVALID_TARGET, NOT_RECORDED, Route, STATUS_DROPPED, STATUS_HELD,
    STATUS_QUEUED, STATUS_RATE_LIMITED, STATUS_UNAVAILABLE, SUPERSEDED, SendReceipt, Sender,
    UNKNOWN_HANDLE, WireMode, derived_handles, handle_address, lock, message_name, parse_handle,
    wall_ms,
};
use super::command::{HubHistory, rows};
use super::{
    ALIAS_AGENT_REQUIRED, ALIAS_RETIRED, Admission, AdmissionRefusal, CHAIN_STOPPED, HELLO_FIRST,
    HUB_FULL, HUB_STORE, MailConnection, MailRouter, MailStore, MailTask, NOT_ATTESTED,
    QUEUED_AT_HUB, Router, RouterState, Stage, TOO_MANY_CLAIMS, root,
};
use crate::permissions::hex_encode;

pub const NO_AGENT: &str =
    "Only a session holding a messaging name the hub granted takes part in commissions";
pub const REQUESTER_ONLY: &str = "Only a commission's requester may cancel it";
pub const SELF_COMMISSION: &str = "An agent cannot commission itself";
pub const CANCELLED_BY_REQUESTER: &str = "Its requester cancelled it";
pub const CANCELLED_BY_OWNER: &str = "Its owner cancelled it";
pub const AWAITING_APPROVAL: &str = "The hub holds it until the assignee's owner approves it";
pub const GUIDE_REQUESTER_ONLY: &str = "Only a commission's requester may guide it";
pub const INTERRUPT_COOLING: &str = "Guidance interrupted this commission less than 10 minutes \
     ago: send plain guidance, or wait";
/// Why a repeat of a request whose commission was pruned before the hub kept its answer refuses.
pub const ANSWER_FORGOTTEN: &str =
    "The commission this request made is gone, and the hub kept no answer to repeat";
/// Why the hub took back mail still queued for the assignee as the
/// commission it is about finished.
pub const COMMISSION_OVER: &str = "The commission finished before its assignee read this";
/// How long an interrupt keeps another from its commission.
pub const INTERRUPT_COOLDOWN_MS: u64 = 10 * 60 * 1000;
/// The name the owner's guidance goes out under.
const OWNER_SENDER: &str = "owner";
const UNREAD_GUIDANCE_LABEL: &str = "Guidance not confirmed read by the assignee: ";
/// The name outcome mail goes out under.
const OUTCOME_SENDER: &str = "commissions";
/// An assignee whose definition holds every inbound message needs its
/// owner's approval of each request.
const HOLD_POLICY: &str = "hold";
/// How soon a deadline sweep or an outcome the hub could not run or mail
/// is tried again.
const SWEEP_RETRY_MS: u64 = 5_000;
const COMMISSION_MAIL_DOMAIN: &str = "caudra commission mail v1\0";
/// As many bytes as a random route token holds.
const DERIVED_TOKEN_BYTES: usize = 16;
const HOST_PART: &str = "host";
const GENERATION_PART: &str = "generation";
const OUTCOME_PART: &str = "outcome";
/// Outcomes one pass of the outbox mails at most.
const OUTCOMES_PER_PASS: usize = 64;

/// What the hub answered a request, which it keeps for the request's repeats.
#[derive(Serialize, Deserialize)]
struct FirstAnswer {
    commission: Commission,
    receipt: Option<SendReceipt>,
}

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
            CommissionError::Invalid(_) | CommissionError::HeldMail(_) => {
                Self::Invalid(error.to_string())
            }
            CommissionError::Log(MessageLogError::Refused(refusal)) => {
                Self::WrongState(refusal.to_string())
            }
            CommissionError::Log(error) => return Err(error),
            CommissionError::WrongState { .. }
            | CommissionError::NotAssignee
            | CommissionError::ApprovalPending
            | CommissionError::IdempotencyMismatch
            | CommissionError::ReportsExhausted
            | CommissionError::ReportsTooFast
            | CommissionError::NotRequester
            | CommissionError::GuidanceExhausted
            | CommissionError::GuidanceTooFast
            | CommissionError::GuidanceUnread
            | CommissionError::InterruptUnread
            | CommissionError::TooManyOpen { .. } => Self::WrongState(error.to_string()),
        })
    }
}

impl From<LedgerFailure> for OwnerRefusal {
    fn from(failure: LedgerFailure) -> Self {
        match failure {
            LedgerFailure::Refused { reason } => Self::WrongState(reason),
            LedgerFailure::Unavailable { reason } | LedgerFailure::Failed { reason } => {
                Self::Unavailable(reason)
            }
        }
    }
}

impl From<OwnerRefusal> for LedgerFailure {
    fn from(refusal: OwnerRefusal) -> Self {
        match refusal {
            OwnerRefusal::Unavailable(reason) => Self::Failed { reason },
            refusal => Self::Refused {
                reason: refusal.to_string(),
            },
        }
    }
}

/// Who sends guidance on a commission, as the hub knows them.
struct Guide {
    /// The requester and its space; none for the hub's owner.
    author: Option<(AgentId, SpaceId)>,
    name: String,
    node: SenderNode,
}

/// Guidance the hub noted and queued for a commission's assignee.
struct Guided {
    commission: Commission,
    note: CommissionNote,
    receipt: SendReceipt,
}

/// The agent a session acts as: the one its granted alias is pinned to.
struct Acting {
    space: SpaceId,
    agent: AgentId,
    /// `@alias#agt_...`, which reaches the agent wherever it runs.
    address: String,
    session: String,
    handle: String,
}

/// The agent a request names.
struct Assignee {
    space: SpaceId,
    agent: AgentId,
    address: String,
    /// Its owner approves each request.
    needs_approval: bool,
}

impl<S> RouterState<S> {
    fn acting(&mut self, endpoint: u64, route: &Route) -> Result<Acting, LedgerFailure>
    where
        S: MailStore,
    {
        let handle = self
            .peer(&route.target())
            .and_then(|peer| self.held_alias(endpoint, peer))
            .ok_or_else(|| refused(NO_AGENT))?;
        let pin = self
            .store
            .pin(&handle)
            .map_err(LedgerFailure::failed)?
            .ok_or_else(|| refused(NO_AGENT))?;
        let (space, name) = split_scoped(&handle);
        let handle = name.to_owned();
        Ok(Acting {
            space,
            address: agent_address(&handle, &pin.agent),
            agent: pin.agent,
            session: route.session.to_string(),
            handle,
        })
    }

    /// Grants a requesting session that holds no alias the first free name
    /// its listed title, then its worktree, then its id spells, pinned to its
    /// machine as a roster would pin it, so the outcome and reports reach it.
    /// A session of a persistent agent keeps the alias it is bound to.
    fn name_requester(&mut self, endpoint: u64, route: &Route, now: u64, hub: &SenderNode)
    where
        S: MailStore,
    {
        let Some(requester) = self
            .peer(&route.target())
            .filter(|peer| peer.agent.is_none() && self.held_alias(endpoint, peer).is_none())
        else {
            return;
        };
        let worktree = requester
            .cwd
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let space = requester.space();
        let candidates = derived_handles(Some(&requester.name), &worktree, route.session);
        for (alias, _) in candidates {
            match self.claim(
                endpoint,
                (route.session, &scoped(space, &alias)),
                true,
                now,
                hub,
            ) {
                Ok(()) => return,
                Err(reason) if reason == TOO_MANY_CLAIMS => return,
                Err(_) => {}
            }
        }
    }

    /// The agent `target`, `@alias` or `@alias#agt_...`, names to a requester
    /// in `space`.
    fn assignee(&mut self, space: SpaceId, target: &str) -> Result<Assignee, LedgerFailure>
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
        let key = self
            .alias_for(Some(space), &alias, agent)
            .map_err(LedgerFailure::failed)?;
        let home = split_scoped(&key).0;
        let tree = self.tree().map_err(LedgerFailure::failed)?;
        if home != space
            && !agent.is_some_and(|id| {
                tree.access(space, ItemKind::Agent, &id.to_string()) == Some(Access::Use)
            })
        {
            return Err(refused(UNKNOWN_HANDLE));
        }
        let agent = match self
            .store
            .resolve(&key, agent.as_ref())
            .map_err(LedgerFailure::failed)?
        {
            Resolution::Agent { agent, .. } => agent.id,
            Resolution::Retired { .. } => return Err(refused(ALIAS_RETIRED)),
            Resolution::RequiresAgentId => return Err(refused(ALIAS_AGENT_REQUIRED)),
            Resolution::Unknown => return Err(refused(UNKNOWN_HANDLE)),
        };
        let needs_approval = self
            .store
            .revision(&agent)
            .map_err(LedgerFailure::failed)?
            .is_some_and(|revision| revision.definition.inbound_policy == HOLD_POLICY);
        Ok(Assignee {
            space: home,
            agent,
            address: agent_address(&alias, &agent),
            needs_approval,
        })
    }

    /// The name the requester of `commission` knows its assignee by.
    fn assignee_name(&mut self, commission: &Commission) -> Result<Option<String>, String>
    where
        S: MailStore,
    {
        match self.address_of(&commission.requester)? {
            (space, Some(_)) => self.named_in(space, &commission.assignee),
            (_, None) => Ok(None),
        }
    }

    /// Leaves in commission mail of the agent `author` what a reader in
    /// `space` may know of it. Mail of the hub and its owner stays as it is.
    fn redact_author(&mut self, delivery: &mut Delivery, author: &AgentId, space: SpaceId)
    where
        S: MailStore,
    {
        if delivery
            .sender
            .viewer
            .take()
            .is_none_or(|from| from == space)
        {
            return;
        }
        let name = self.named_in(space, author).ok().flatten();
        delivery.sender.redact(name.as_deref().map(handle_address));
    }

    /// Leaves out of `answer`, for the agent `reader` in `space`, where an
    /// agent of another space works.
    fn redact_places(&mut self, answer: &mut CommissionAnswer, reader: &AgentId, space: SpaceId)
    where
        S: MailStore,
    {
        for commission in answer.commissions_mut() {
            if commission.live.is_some()
                && commission.assignee != *reader
                && !self
                    .address_of(&commission.assignee)
                    .is_ok_and(|(home, _)| home == space)
            {
                commission.live = None;
            }
        }
    }

    /// Refuses a report on a commission whose chain `stamp` was stopped or
    /// spent its budget, as a send to its `requester` would be refused.
    fn chain_admits(
        &mut self,
        requester: &AgentId,
        stamp: &ChainStamp,
        now: u64,
    ) -> Result<(), LedgerFailure>
    where
        S: MailStore,
    {
        if self
            .store
            .stopped(&stamp.chain_id)
            .map_err(LedgerFailure::failed)?
            .is_some()
        {
            return Err(refused(CHAIN_STOPPED));
        }
        match self.admission(Stage::Send, Some(requester), Some(&stamp.chain_id), now) {
            Ok(()) => Ok(()),
            Err(AdmissionRefusal::ChainSpent(reason)) => {
                self.exhaust_chain(&stamp.chain_id, &reason, now);
                Err(refused(&reason))
            }
            Err(AdmissionRefusal::Limit(reason)) => Err(refused(&reason)),
            Err(AdmissionRefusal::Store(error)) => Err(LedgerFailure::failed(error)),
        }
    }

    /// Puts `delivery`, a progress report, in place of the progress report
    /// on its commission last queued for `requester`, while no receiver was
    /// offered it, so reports keep their order. Answers the report it
    /// replaced.
    fn coalesce(&mut self, requester: &AgentId, delivery: &Delivery) -> Option<Delivery>
    where
        S: MailStore,
    {
        let newer = delivery.commission.as_ref()?;
        let sender_route = delivery.sender.route.target();
        let rows = self
            .store
            .queued(requester)
            .inspect_err(|error| warn!(%error, "queued commission reports unread"))
            .ok()?;
        let row = rows
            .into_iter()
            .rfind(|row| row.mail.sender_route == sender_route)
            .filter(|row| row.admission.is_none() && !self.offered.contains_key(&row.id))?;
        let older = serde_json::from_str::<Delivery>(&row.mail.delivery)
            .ok()
            .filter(|older| {
                older
                    .commission
                    .as_ref()
                    .is_some_and(|older| older.superseded_by(newer))
            })?;
        let encoded = serde_json::to_string(delivery).ok()?;
        match self.store.replace(row.id, &delivery.message_id, &encoded) {
            Ok(true) => Some(older),
            Ok(false) => None,
            Err(error) => {
                warn!(%error, row = row.id, "commission report not coalesced");
                None
            }
        }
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
        Admission::Failed(receipt) => {
            LedgerFailure::failed(receipt.reason.unwrap_or(receipt.status))
        }
        Admission::Forward(_) | Admission::Queued { .. } => LedgerFailure::failed(NOT_RECORDED),
    }
}

/// What the hub answers at once for mail it sends on a commission's behalf.
enum Mailed {
    /// The queue took the mail, or said why not.
    Answered(SendReceipt),
    /// The hub's history or store failed to take the mail.
    Failed(SendReceipt),
}

impl Mailed {
    fn receipt(&self) -> &SendReceipt {
        let (Self::Answered(receipt) | Self::Failed(receipt)) = self;
        receipt
    }

    fn into_receipt(self) -> SendReceipt {
        let (Self::Answered(receipt) | Self::Failed(receipt)) = self;
        receipt
    }

    fn unavailable(delivery: &Delivery, reason: &str) -> Self {
        Self::Failed(SendReceipt::new(
            STATUS_UNAVAILABLE,
            &delivery.message_id,
            Some(reason),
        ))
    }

    /// The failure a commission answers when the queue did not take the mail.
    fn failure(self) -> LedgerFailure {
        admission_failure(match self {
            Self::Answered(receipt) => Admission::Answer(receipt),
            Self::Failed(receipt) => Admission::Failed(receipt),
        })
    }
}

/// Runs `job` on the history after everything queued before it. A refused
/// change answers its reason; a history that could not answer failed.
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
        Err(reason) => Err(LedgerFailure::Failed { reason }),
    }
}

fn load(log: &mut MessageLog, id: CommissionId) -> Result<Commission, CommissionError> {
    log.commissions()
        .commission(&id)?
        .ok_or(CommissionError::Unknown(id))
}

fn party(
    log: &mut MessageLog,
    id: CommissionId,
    agent: AgentId,
) -> Result<Commission, CommissionError> {
    let commission = load(log, id)?;
    if commission.requester != agent && commission.assignee != agent {
        return Err(CommissionError::Unknown(id));
    }
    Ok(commission)
}

/// `id`, once `agent` is its assignee.
fn assigned_to(
    log: &mut MessageLog,
    id: CommissionId,
    agent: AgentId,
) -> Result<Commission, CommissionError> {
    let commission = party(log, id, agent)?;
    if commission.assignee != agent {
        return Err(CommissionError::NotAssignee);
    }
    Ok(commission)
}

/// What the requester of `commission` reads of how it finished, with how
/// much guidance its assignee never confirmed it read.
fn outcome_text(commission: &Commission, unread_guidance: u32) -> String {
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
    if unread_guidance > 0 {
        text.push_str(&format!("\n{UNREAD_GUIDANCE_LABEL}{unread_guidance}"));
    }
    text
}

/// What the hub attests about a request for `commission` it mails.
fn request_tag(commission: &Commission, approved: bool) -> CommissionTag {
    CommissionTag {
        id: commission.id,
        deadline_ms: commission.deadline_ms,
        outcome: None,
        report: None,
        approved,
        finish: None,
        guidance: None,
    }
}

fn requested_answer(commission: Commission, receipt: Option<SendReceipt>) -> CommissionAnswer {
    CommissionAnswer::Requested {
        commission: Box::new(commission),
        receipt,
        alias: None,
    }
}

/// The answer the hub kept as `kept`, unless it no longer reads.
fn kept_answer(kept: &str) -> Option<CommissionAnswer> {
    serde_json::from_str::<FirstAnswer>(kept)
        .inspect_err(|error| warn!(%error, "kept commission answer unreadable"))
        .ok()
        .map(|first| requested_answer(first.commission, first.receipt))
}

/// The owner's approval of `id` at revision `expected`, with the request mail it releases,
/// whose pending delivery the approval records. The mail goes to the `space` of the assignee and
/// the `address` it has now, unless its name was retired. A held mail that does not read commits
/// nothing.
fn approve_held(
    log: &mut MessageLog,
    id: CommissionId,
    expected: u32,
    now: u64,
    (space, address): (SpaceId, Option<String>),
) -> Result<(Commission, Delivery), CommissionError> {
    log.commissions().approve(&id, expected, now, |mail| {
        let mut delivery =
            serde_json::from_str::<Delivery>(mail).map_err(|error| error.to_string())?;
        if let Some(address) = address {
            delivery.target = address;
        }
        Ok((party_recipient(&delivery.target, space), delivery))
    })
}

/// The recipient the history records for mail to a party to a commission, the agent at
/// `address` in `space`.
fn party_recipient(address: &str, space: SpaceId) -> MessageRecipient {
    MessageRecipient {
        session: address.to_owned(),
        name: None,
        handle: None,
        space: Some(space),
    }
}

fn queued(message_id: &str) -> SendReceipt {
    SendReceipt::new(STATUS_QUEUED, message_id, Some(QUEUED_AT_HUB))
}

fn held(message_id: &str) -> SendReceipt {
    SendReceipt::new(STATUS_HELD, message_id, Some(AWAITING_APPROVAL))
}

/// The receipt of request mail `message_id` as `delivery` records it: queued until the queue
/// reports what became of it.
fn recorded_receipt(message_id: &str, delivery: &DeliveryRecord) -> SendReceipt {
    match delivery.status.as_str() {
        PENDING => queued(message_id),
        status => SendReceipt::new(status, message_id, delivery.reason.as_deref()),
    }
}

/// The request mail of `commission` as the history recorded it, for its assignee at `address`.
fn request_mail(commission: &Commission, stored: StoredMessage, address: &str) -> Option<Delivery> {
    let message = stored.message;
    Some(Delivery {
        message_id: message.message_id,
        issued_ms: message.created_ms,
        target: address.to_owned(),
        sender: Sender::from_history(&message.sender)?,
        text: message.text,
        reply_to: message.reply_to,
        reply_sender: None,
        audience: PeerAudience::Direct,
        cause: None,
        chain: None,
        commission: Some(request_tag(
            commission,
            commission.approval == Approval::Approved,
        )),
        thread: None,
        quiet: false,
    })
}

/// A token only `commission` and `part` derive, so mail the hub sends again
/// for it keeps its identity.
fn derived_token(commission: &CommissionId, part: &str) -> String {
    let digest = Sha256::new()
        .chain_update(COMMISSION_MAIL_DOMAIN)
        .chain_update(commission.to_string())
        .chain_update(part)
        .finalize();
    hex_encode(&digest[..DERIVED_TOKEN_BYTES])
}

/// The route the hub mails the requester of `commission` from, which
/// nothing listens on, so nothing can reply to it. One route per
/// commission keeps its reports and outcome in order, and apart from
/// another commission's in the requester's rate and duplicate checks.
fn commission_route(commission: &CommissionId) -> Route {
    Route {
        host: derived_token(commission, HOST_PART),
        session: script_session(&commission.to_string()),
        generation: derived_token(commission, GENERATION_PART),
    }
}

/// Hub mail to `target`, a party to `commission`, from its route, on its
/// chain at the request's hop, never a hop further, so reports, guidance and
/// outcome never run a chain out of hops. The recipient knows it by its
/// commission tag, which only the hub sets.
fn commission_mail(
    commission: &Commission,
    target: String,
    (message_id, name, node): (String, String, SenderNode),
    text: String,
    tag: CommissionTag,
) -> Delivery {
    Delivery {
        message_id,
        issued_ms: wall_ms(),
        target,
        sender: Sender {
            route: commission_route(&commission.id),
            name,
            handle: None,
            canonical_cwd: None,
            mode: WireMode::Build,
            permission_mode: PermissionMode::Ask,
            external: false,
            hook: None,
            node: Some(node),
            ingress_token: None,
            viewer: None,
            external_hold: false,
        },
        text,
        reply_to: None,
        reply_sender: None,
        audience: PeerAudience::Direct,
        cause: None,
        chain: commission.chain.clone(),
        commission: Some(tag),
        thread: None,
        quiet: false,
    }
}

/// The hub's mail to the requester of a finished `commission`, under the
/// one message id its outcome ever goes by. `assignee` is the alias the
/// assignee holds.
fn outcome_delivery(
    commission: &Commission,
    (assignee, unread_guidance): (Option<String>, u32),
    hub: &SenderNode,
) -> Delivery {
    let finish = CommissionFinish {
        assignee,
        result: commission.result.clone(),
        evidence: commission.evidence.clone(),
        reason: commission.reason.clone(),
        chain: commission
            .chain
            .as_ref()
            .map(|chain| chain.chain_id.clone()),
        unread_guidance,
    };
    commission_mail(
        commission,
        commission.requester_route.clone(),
        (
            derived_token(&commission.id, OUTCOME_PART),
            OUTCOME_SENDER.into(),
            hub.clone(),
        ),
        outcome_text(commission, unread_guidance),
        CommissionTag {
            outcome: Some(commission.state),
            finish: Some(Box::new(finish)),
            ..request_tag(commission, false)
        },
    )
}

/// The note of the `assignee` on `commission`, as the hub mails it to the
/// requester from the assignee's machine `node`.
fn report_delivery(
    commission: &Commission,
    (kind, note): (ReportKind, &CommissionNote),
    assignee: &Acting,
    node: SenderNode,
) -> Delivery {
    let mut delivery = commission_mail(
        commission,
        commission.requester_route.clone(),
        (
            note.message_id.clone(),
            handle_address(&assignee.handle),
            node,
        ),
        note.body.clone(),
        CommissionTag {
            report: Some(kind),
            ..request_tag(commission, false)
        },
    );
    delivery.sender.viewer = Some(assignee.space);
    delivery
}

/// Whether the hub keeps an outcome owed after `receipt`: the queue could
/// not take it yet.
fn outcome_waits(receipt: &SendReceipt) -> bool {
    matches!(
        receipt.status.as_str(),
        STATUS_UNAVAILABLE | STATUS_RATE_LIMITED
    ) || receipt.reason.as_deref() == Some(HUB_FULL)
}

impl<S: MailStore> MailConnection<S> {
    pub(super) fn commission(
        &self,
        id: u64,
        route: &str,
        op: CommissionOp,
    ) -> Result<Option<MailTask>, MailError> {
        self.router.refresh_detached();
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
        let (route, acting, unlisted) = {
            let mut state = lock(&self.state);
            let route = state.attested_route(endpoint, route)?;
            if state.peer(&route.target()).is_none() {
                return Err(refused(NOT_ATTESTED));
            }
            if matches!(op, CommissionOp::Request { .. }) {
                state.name_requester(endpoint, &route, now, &self.hub);
            }
            let acting = state.acting(endpoint, &route)?;
            let unlisted = !state
                .owners
                .get(&scoped(acting.space, &acting.handle))
                .is_some_and(|owner| owner.listed);
            (route, acting, unlisted)
        };
        let (agent, space) = (acting.agent, acting.space);
        let commission = |commission: Commission| CommissionAnswer::Commission {
            commission: Box::new(commission),
        };
        let changes = !matches!(
            op,
            CommissionOp::Request { .. }
                | CommissionOp::Show { .. }
                | CommissionOp::List { .. }
                | CommissionOp::Page { .. }
                | CommissionOp::Renew { .. }
                | CommissionOp::Progress { .. }
                | CommissionOp::Guide { .. }
        );
        let mut answer = match op {
            CommissionOp::Request {
                target,
                key,
                deadline_ms,
                delivery,
            } => {
                let alias = unlisted.then(|| acting.handle.clone());
                let mut answer = self
                    .request(
                        endpoint,
                        &route,
                        acting,
                        (&target, key, deadline_ms),
                        *delivery,
                    )
                    .await?;
                if let CommissionAnswer::Requested { alias: named, .. } = &mut answer {
                    *named = alias;
                }
                answer
            }
            CommissionOp::Show { commission: id } => {
                let (shown, notes) = commissions(ledger, move |log| {
                    let shown = party(log, id, agent)?;
                    let notes = log.commissions().notes(&id, MAX_SHOWN_NOTES)?;
                    Ok((shown, notes))
                })
                .await?;
                CommissionAnswer::Shown {
                    commission: Box::new(shown),
                    notes,
                }
            }
            CommissionOp::List { limit } => CommissionAnswer::Commissions {
                commissions: commissions(ledger, move |log| {
                    log.commissions().of_agent(&agent, rows(limit))
                })
                .await?,
                cut: false,
            },
            CommissionOp::Page { before, limit } => {
                let query = CommissionQuery {
                    requester: Some(agent),
                    before,
                    limit: rows(limit),
                    ..CommissionQuery::default()
                };
                let page = commissions(ledger, move |log| log.commissions().list(&query)).await?;
                CommissionAnswer::Paged {
                    commissions: page
                        .commissions
                        .into_iter()
                        .map(|listed| listed.commission)
                        .collect(),
                    next: page.next,
                }
            }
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
                self.owe_outcomes().await;
                commission(declined)
            }
            CommissionOp::Claim { commission: id } => {
                let worker = Worker {
                    session: acting.session,
                    route: route.target(),
                    name: None,
                    handle: Some(acting.handle),
                };
                let placement = Placement {
                    node: lock(&self.state)
                        .endpoints
                        .get(&endpoint)
                        .map_or_else(|| self.hub.id.clone(), |linked| linked.node.id.clone()),
                    generation: route.generation.clone(),
                };
                let claimed = commissions(ledger, move |log| {
                    let current = assigned_to(log, id, agent)?;
                    log.commissions().claim(
                        &id,
                        &agent,
                        (&worker, &placement),
                        current.revision,
                        now,
                    )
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
                kind,
                note,
            } => commission(
                self.report(endpoint, &acting, (id, token), (kind, note))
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
                self.owe_outcomes().await;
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
                self.owe_outcomes().await;
                commission(failed)
            }
            CommissionOp::Guide {
                commission: id,
                text,
                interrupt,
            } => {
                let node = lock(&self.state)
                    .endpoints
                    .get(&endpoint)
                    .map(|linked| linked.node.clone())
                    .ok_or_else(|| LedgerFailure::unavailable(HELLO_FIRST))?;
                let guide = Guide {
                    author: Some((agent, space)),
                    name: handle_address(&acting.handle),
                    node,
                };
                let guided = self.guide(id, None, guide, (text, interrupt)).await?;
                CommissionAnswer::Guided {
                    commission: Box::new(guided.commission),
                    note: Box::new(guided.note),
                    receipt: guided.receipt,
                }
            }
            CommissionOp::Cancel {
                commission: id,
                reason,
            } => {
                let (cancelled, holder) = commissions(ledger, move |log| {
                    let current = party(log, id, agent)?;
                    if current.requester != agent {
                        return Ok(Err(REQUESTER_ONLY));
                    }
                    let holder = log.commissions().holder(&id)?;
                    let cancelled =
                        log.commissions()
                            .withdraw(&id, current.revision, &reason, now)?;
                    Ok(Ok((cancelled, holder)))
                })
                .await?
                .map_err(refused)?;
                if let Some(holder) = holder {
                    self.revoke(id, &holder, CANCELLED_BY_REQUESTER);
                }
                self.take_back_mail(&cancelled).await;
                commission(cancelled)
            }
        };
        if changes {
            self.inbox_changed();
        }
        lock(&self.state).redact_places(&mut answer, &agent, space);
        Ok(answer)
    }

    pub(super) fn inbox_changed(&self) {
        lock(&self.state).store.inbox_changed();
    }

    /// Mails the request the owner approved to its assignee, through the
    /// durable queue as any request, unless a repeat of the request queued it
    /// first. One that cannot go out is cancelled, and its requester told why.
    async fn release(
        self: &Arc<Self>,
        commission: Commission,
        mut delivery: Delivery,
    ) -> Result<Commission, OwnerRefusal> {
        delivery.commission = Some(request_tag(&commission, true));
        let target = delivery.target.clone();
        let stamp = delivery.chain.clone().unwrap_or_else(|| root(&delivery));
        let reason = match self.mail_once(commission.assignee, delivery, &target, stamp)? {
            Some(mailed) if mailed.receipt().status != STATUS_QUEUED => {
                let receipt = mailed.into_receipt();
                receipt.reason.unwrap_or(receipt.status)
            }
            _ => return Ok(commission),
        };
        let (id, now) = (commission.id, (self.options.clock)());
        let cancelled = owned(self.ledger()?, move |log| {
            let current = load(log, id)?;
            log.commissions()
                .cancel(&id, current.revision, &reason, now)
        })
        .await?;
        self.inbox_changed();
        self.owe_outcomes().await;
        Ok(cancelled)
    }

    /// Records the request `delivery` carries for the agent `target` names,
    /// once the hub admits it as any send, and mails it to the assignee's
    /// durable queue. A key the requester used before answers as
    /// [`Self::replayed`] says, before the hub admits anything.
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
        let replay = {
            let (agent, key) = (requester.agent, key.clone());
            let digest = request_digest(target, &delivery.text, deadline_ms);
            commissions(ledger, move |log| {
                log.commissions().replay(&agent, &key, &digest)
            })
            .await?
        };
        if let Some(replay) = replay {
            return self.replayed(replay, now).await;
        }
        let (assignee, stamp) = {
            let mut state = lock(&self.state);
            let assignee = state.assignee(requester.space, target)?;
            if assignee.agent == requester.agent {
                return Err(refused(SELF_COMMISSION));
            }
            let stamp = state
                .placed(
                    endpoint,
                    &assignee.address,
                    &mut delivery,
                    now,
                    &self.options,
                )
                .map_err(|admission| admission_failure(*admission))?;
            state
                .check_hops(Some(&assignee.agent), &stamp)
                .map_err(|refusal| {
                    admission_failure(refusal.answer(&delivery.message_id, &assignee.address))
                })?;
            (assignee, stamp)
        };
        let entry = delivery.history_entry(now);
        let held_mail = if assignee.needs_approval {
            lock(&self.state).redact_sender(&mut delivery, assignee.space);
            delivery.target.clone_from(&assignee.address);
            delivery.chain = Some(stamp.clone());
            Some(
                serde_json::to_string(&delivery)
                    .map_err(|error| LedgerFailure::failed(error.to_string()))?,
            )
        } else {
            None
        };
        let new = NewCommission {
            requester: requester.agent,
            requester_route: requester.address,
            assignee: assignee.agent,
            key,
            target: target.to_owned(),
            request: entry,
            recipient: party_recipient(&assignee.address, assignee.space),
            deadline_ms,
            held_mail,
            chain: Some(stamp.clone()),
            mail_row: None,
        };
        let requested =
            commissions(ledger, move |log| log.commissions().request(&new, now)).await?;
        let commission = match requested {
            Requested::Replayed(replay) => return self.replayed(*replay, now).await,
            Requested::Created(commission) => *commission,
        };
        if commission.deadline_ms.is_some() {
            self.deadlines.notify(usize::MAX);
        }
        self.inbox_changed();
        if commission.approval == Approval::Pending {
            let receipt = held(&delivery.message_id);
            return self.first_answer(commission, Some(receipt)).await;
        }
        delivery.commission = Some(request_tag(&commission, false));
        let message_id = delivery.message_id.clone();
        let (commission, receipt) = self
            .mail_request(commission, delivery, &assignee.address, stamp, now)
            .await?;
        let receipt = receipt.unwrap_or_else(|| queued(&message_id));
        self.first_answer(commission, Some(receipt)).await
    }

    /// Keeps what the hub answers the first request of `commission` for the request's repeats,
    /// unless a concurrent repeat kept one first, and answers what was kept.
    async fn first_answer(
        self: &Arc<Self>,
        commission: Commission,
        receipt: Option<SendReceipt>,
    ) -> Result<CommissionAnswer, LedgerFailure> {
        let id = commission.id;
        let answer = serde_json::to_string(&FirstAnswer {
            commission,
            receipt,
        })
        .map_err(|error| LedgerFailure::failed(error.to_string()))?;
        let kept = commissions(self.ledger()?, move |log| {
            log.commissions().answered(&id, &answer)
        })
        .await?;
        kept_answer(&kept).ok_or_else(|| refused(ANSWER_FORGOTTEN))
    }

    /// What a repeated request answers: what the hub answered the first, as kept. A request a
    /// crash kept from its assignee's queue, after the hub recorded it, goes out now, and only
    /// once.
    async fn replayed(
        self: &Arc<Self>,
        replay: Replay,
        now: u64,
    ) -> Result<CommissionAnswer, LedgerFailure> {
        let (commission, request, delivery, kept) = match replay {
            Replay::Pruned { answer } => {
                return answer
                    .as_deref()
                    .and_then(kept_answer)
                    .ok_or_else(|| refused(ANSWER_FORGOTTEN));
            }
            Replay::Kept(kept) => {
                let KeptRequest {
                    commission,
                    request,
                    delivery,
                    answer,
                } = *kept;
                (commission, request, delivery, answer)
            }
        };
        let (commission, receipt) = self.resent(commission, request, delivery, now).await?;
        match kept.as_deref().and_then(kept_answer) {
            Some(answer) => Ok(answer),
            None => self.first_answer(commission, receipt).await,
        }
    }

    /// `commission` with the receipt of its request mail as the mail stands now, after mailing
    /// a request that a crash kept from its assignee's queue.
    async fn resent(
        self: &Arc<Self>,
        commission: Commission,
        request: Option<StoredMessage>,
        delivery: Option<DeliveryRecord>,
        now: u64,
    ) -> Result<(Commission, Option<SendReceipt>), LedgerFailure> {
        let Some(request) = request else {
            return Ok((commission, None));
        };
        let message_id = request.message.message_id.clone();
        if commission.approval == Approval::Pending {
            return Ok((commission, Some(held(&message_id))));
        }
        let Some(delivery) = delivery else {
            return Ok((commission, None));
        };
        let recorded = recorded_receipt(&message_id, &delivery);
        let address = delivery.recipient_session;
        let unqueued = commission.state == CommissionState::Requested
            && now.saturating_sub(commission.created_ms) < LINK_RETENTION_MS;
        let mail = commission
            .chain
            .clone()
            .filter(|_| unqueued)
            .zip(request_mail(&commission, request, &address));
        let Some((stamp, mail)) = mail else {
            return Ok((commission, Some(recorded)));
        };
        let (commission, receipt) = self
            .mail_request(commission, mail, &address, stamp, now)
            .await?;
        Ok((commission, Some(receipt.unwrap_or(recorded))))
    }

    /// Mails `commission`'s request `delivery` to its assignee at `address` under `stamp`, and
    /// withdraws the commission when the mail cannot go out. No receipt when the assignee's
    /// queue took the mail before.
    async fn mail_request(
        self: &Arc<Self>,
        commission: Commission,
        delivery: Delivery,
        address: &str,
        stamp: ChainStamp,
        now: u64,
    ) -> Result<(Commission, Option<SendReceipt>), LedgerFailure> {
        let Some(mailed) = self.mail_once(commission.assignee, delivery, address, stamp)? else {
            return Ok((commission, None));
        };
        let receipt = mailed.into_receipt();
        if receipt.status == STATUS_QUEUED {
            return Ok((commission, Some(receipt)));
        }
        let (id, reason) = (commission.id, receipt.reason.clone().unwrap_or_default());
        let withdrawn = commissions(self.ledger()?, move |log| {
            let current = load(log, id)?;
            log.commissions()
                .withdraw(&id, current.revision, &reason, now)
        })
        .await?;
        Ok((withdrawn, Some(receipt)))
    }

    /// [`Self::mail`] for mail to `agent`, unless its queue took the mail before: `None` then.
    /// The check and the queueing hold the router's lock together, so two attempts never both
    /// queue it.
    fn mail_once(
        self: &Arc<Self>,
        agent: AgentId,
        delivery: Delivery,
        target: &str,
        stamp: ChainStamp,
    ) -> Result<Option<Mailed>, LedgerFailure> {
        let (sender_route, message_id) =
            (delivery.sender.route.target(), delivery.message_id.clone());
        let now = (self.options.clock)();
        let admission = {
            let mut state = lock(&self.state);
            let taken = state
                .store
                .linked(&LinkRecipient::Agent(agent), &sender_route, &message_id)
                .map_err(LedgerFailure::failed)?;
            if taken.is_some() {
                return Ok(None);
            }
            state.route(target, delivery, stamp, now, &self.options)
        };
        Ok(Some(self.sent(admission, sender_route, message_id, target)))
    }

    /// Queues commission mail for its target, an agent's durable address, on
    /// its chain, answering at once: queued, or why not. The queue delivers
    /// it in the background and the history records what became of it.
    fn mail(self: &Arc<Self>, delivery: Delivery) -> Mailed {
        let (sender_route, message_id) =
            (delivery.sender.route.target(), delivery.message_id.clone());
        let target = delivery.target.clone();
        let stamp = delivery.chain.clone().unwrap_or_else(|| root(&delivery));
        let now = (self.options.clock)();
        let admission = lock(&self.state).route(&target, delivery, stamp, now, &self.options);
        self.sent(admission, sender_route, message_id, &target)
    }

    /// The receipt `admission` answers at once, while what became of the mail reaches the
    /// history once it settles.
    fn sent(
        self: &Arc<Self>,
        admission: Admission,
        sender_route: String,
        message_id: String,
        target: &str,
    ) -> Mailed {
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
        let receipt = match &admission {
            Admission::Answer(receipt) => {
                record(receipt);
                return Mailed::Answered(receipt.clone());
            }
            Admission::Failed(receipt) => {
                record(receipt);
                return Mailed::Failed(receipt.clone());
            }
            Admission::Forward(forward) => queued(&forward.message_id),
            Admission::Queued { message_id, .. } => queued(message_id),
        };
        let router = Arc::clone(self);
        smol::spawn(async move {
            let receipt = router.settle(admission).await;
            record(&receipt);
        })
        .detach();
        Mailed::Answered(receipt)
    }

    /// Records the assignee's report on `id` under the lease `token` holds
    /// and mails it to the requester on the commission's chain, in place of
    /// an older progress report still waiting at the hub.
    async fn report(
        self: &Arc<Self>,
        endpoint: u64,
        acting: &Acting,
        (id, token): (CommissionId, String),
        (kind, body): (ReportKind, String),
    ) -> Result<Commission, LedgerFailure> {
        let ledger = self.ledger()?;
        let now = (self.options.clock)();
        let agent = acting.agent;
        let assigned = commissions(ledger, move |log| assigned_to(log, id, agent)).await?;
        let node = {
            let mut state = lock(&self.state);
            if let Some(stamp) = &assigned.chain {
                state.chain_admits(&assigned.requester, stamp, now)?;
            }
            state
                .endpoints
                .get(&endpoint)
                .map(|linked| linked.node.clone())
                .ok_or_else(|| LedgerFailure::unavailable(HELLO_FIRST))?
        };
        let report = NewReport {
            kind,
            author: agent,
            body,
            message_id: message_name().map_err(LedgerFailure::failed)?,
        };
        let (commission, note) = commissions(ledger, move |log| {
            log.commissions().report(&id, &token, &report, now)
        })
        .await?;
        let mailed = self
            .mail_requester(
                &commission,
                report_delivery(&commission, (kind, &note), acting, node),
            )
            .await;
        if mailed.receipt().status != STATUS_QUEUED {
            return Err(mailed.failure());
        }
        Ok(commission)
    }

    /// Records `delivery` to the requester of `commission` and queues it at
    /// the address the requester has now, on the commission's chain, a
    /// progress report in place of an older one that waits unoffered.
    async fn mail_requester(
        self: &Arc<Self>,
        commission: &Commission,
        mut delivery: Delivery,
    ) -> Mailed {
        let requester = lock(&self.state).address_of(&commission.requester);
        let (space, address) = match requester {
            Ok(requester) => requester,
            Err(error) => {
                warn!(%error, commission = %commission.id, "commission requester alias unread");
                return Mailed::unavailable(&delivery, HUB_STORE);
            }
        };
        if let Some(address) = address {
            delivery.target = address;
        }
        let assignee = &commission.assignee;
        let ledger = match self
            .recorded(commission, &mut delivery, assignee, space)
            .await
        {
            Ok(ledger) => ledger,
            Err(unrecorded) => return unrecorded,
        };
        let replaced = lock(&self.state).coalesce(&commission.requester, &delivery);
        if let Some(replaced) = replaced {
            ledger.history.receipt(
                delivery.sender.route.target(),
                replaced.message_id,
                replaced.target,
                STATUS_DROPPED.into(),
                Some(SUPERSEDED.into()),
            );
            return Mailed::Answered(queued(&delivery.message_id));
        }
        self.mail(delivery)
    }

    /// Records `delivery` about `commission` to a reader in `space` in the
    /// hub's history, and then leaves of its sender, `author` or the hub or
    /// its owner, what `space` may know. Answers the history, or the receipt
    /// of mail it could not record.
    async fn recorded(
        &self,
        commission: &Commission,
        delivery: &mut Delivery,
        author: &AgentId,
        space: SpaceId,
    ) -> Result<&HubHistory, Mailed> {
        let ledger = self
            .ledger()
            .map_err(|_| Mailed::unavailable(delivery, NOT_RECORDED))?;
        let mut entry = delivery.history_entry((self.options.clock)());
        // The hub and its owner write from the space they write to, whose
        // agents then read whom the mail is from.
        entry.sender.space.get_or_insert(space);
        let recipient = party_recipient(&delivery.target, space);
        if let Err(error) = ledger.history.record(entry, vec![recipient]).await {
            warn!(%error, commission = %commission.id, "commission mail not recorded");
            return Err(Mailed::unavailable(delivery, NOT_RECORDED));
        }
        lock(&self.state).redact_author(delivery, author, space);
        Ok(ledger)
    }

    /// Notes `text` from `guide` for the assignee of commission `id`, at
    /// revision `expected` when given, and mails it to the assignee on the
    /// commission's chain at the request's hop, where it may wake the
    /// assignee as any mail does. An interrupt stops the assignee's step only
    /// while the commission is in progress, and never within
    /// [`INTERRUPT_COOLDOWN_MS`] of the last one.
    async fn guide(
        self: &Arc<Self>,
        id: CommissionId,
        expected: Option<u32>,
        guide: Guide,
        (text, interrupt): (String, bool),
    ) -> Result<Guided, OwnerRefusal> {
        let ledger = self.ledger()?;
        let now = (self.options.clock)();
        let author = guide.author.map(|(agent, _)| agent);
        let current = owned(ledger, move |log| match author {
            Some(agent) => party(log, id, agent),
            None => load(log, id),
        })
        .await?;
        if author.is_some_and(|author| author != current.requester) {
            return Err(OwnerRefusal::WrongState(GUIDE_REQUESTER_ONLY.into()));
        }
        let (space, address) = {
            let mut state = lock(&self.state);
            if interrupt
                && current.state == CommissionState::InProgress
                && state
                    .interrupts
                    .get(&id)
                    .is_some_and(|last| now < last.saturating_add(INTERRUPT_COOLDOWN_MS))
            {
                return Err(OwnerRefusal::WrongState(INTERRUPT_COOLING.into()));
            }
            let (space, address) = state
                .address_of(&current.assignee)
                .map_err(OwnerRefusal::Unavailable)?;
            if let Some((_, from)) = guide.author
                && from != space
            {
                let tree = state.tree().map_err(OwnerRefusal::Unavailable)?;
                let assignee = current.assignee.to_string();
                if tree.access(from, ItemKind::Agent, &assignee) != Some(Access::Use) {
                    return Err(refused(UNKNOWN_HANDLE).into());
                }
            }
            let address = address.ok_or_else(|| OwnerRefusal::WrongState(ALIAS_RETIRED.into()))?;
            if let Some(stamp) = &current.chain {
                state.chain_admits(&current.assignee, stamp, now)?;
            }
            (space, address)
        };
        let from = match author {
            Some(_) => GuidanceFrom::Requester,
            None => GuidanceFrom::Owner,
        };
        let new = NewGuidance {
            author,
            body: text,
            route: commission_route(&id).target(),
            message_id: message_name().map_err(OwnerRefusal::Unavailable)?,
            interrupt,
        };
        let (commission, note) = owned(ledger, move |log| {
            log.commissions().guide(&id, expected, &new, now)
        })
        .await?;
        self.inbox_changed();
        if note.interrupt {
            lock(&self.state).interrupts.insert(id, now);
        }
        let mut delivery = commission_mail(
            &commission,
            address,
            (note.message_id.clone(), guide.name, guide.node),
            note.body.clone(),
            CommissionTag {
                guidance: Some(GuidanceTag {
                    from,
                    interrupt: note.interrupt,
                }),
                ..request_tag(&commission, false)
            },
        );
        delivery.sender.viewer = guide.author.map(|(_, space)| space);
        let requester = &commission.requester;
        let mailed = match self
            .recorded(&commission, &mut delivery, requester, space)
            .await
        {
            Ok(_) => self.mail(delivery),
            Err(unrecorded) => unrecorded,
        };
        if mailed.receipt().status != STATUS_QUEUED {
            return Err(mailed.failure().into());
        }
        let mut receipt = mailed.into_receipt();
        if interrupt && !note.interrupt {
            receipt.reason = Some(INTERRUPT_DOWNGRADED.into());
        }
        Ok(Guided {
            commission,
            note,
            receipt,
        })
    }

    /// Takes back the request of finished `commission` and the guidance on
    /// it that the hub still queues for its assignee, answering how much of
    /// all the guidance the assignee never confirmed it read.
    async fn take_back_mail(&self, commission: &Commission) -> u32 {
        let id = commission.id;
        let now = (self.options.clock)();
        {
            let mut state = lock(&self.state);
            state.interrupts.remove(&id);
            let queued = state
                .store
                .queued(&commission.assignee)
                .inspect_err(|error| warn!(%error, commission = %id, "queued mail unread"))
                .unwrap_or_default();
            for row in queued {
                if row.admission.is_some()
                    || state.offered.contains_key(&row.id)
                    || !is_about(&row.mail.delivery, id)
                {
                    continue;
                }
                if let Err(error) = state.store.reject(row.id, COMMISSION_OVER, now) {
                    warn!(%error, row = row.id, commission = %id, "unread mail not taken back");
                }
            }
        }
        let Ok(ledger) = self.ledger() else {
            return 0;
        };
        let route = commission_route(&id).target();
        commissions(ledger, move |log| {
            log.commissions().unread_guidance(&id, &route)
        })
        .await
        .unwrap_or_else(|failure| {
            warn!(reason = %failure.reason(), commission = %id, "unread guidance not counted");
            0
        })
    }

    /// Mails the outcomes requesters are owed now. One that waits has the
    /// deadline watcher try again.
    async fn owe_outcomes(self: &Arc<Self>) {
        if self.mail_outcomes().await {
            self.deadlines.notify(usize::MAX);
        }
    }

    /// Mails the requesters the outcomes of finished commissions they are
    /// owed, and marks each mailed once the queue took or refused it for
    /// good. A crash in between mails it again under its one message id,
    /// which the queue takes once. Answers whether any still waits.
    async fn mail_outcomes(self: &Arc<Self>) -> bool {
        let Ok(ledger) = self.ledger() else {
            return false;
        };
        loop {
            let due = match commissions(ledger, |log| {
                log.commissions().due_outcomes(OUTCOMES_PER_PASS)
            })
            .await
            {
                Ok(due) => due,
                Err(failure) => {
                    warn!(reason = %failure.reason(), "owed commission outcomes unread");
                    return true;
                }
            };
            let more = due.len() == OUTCOMES_PER_PASS;
            let mut waiting = false;
            for commission in due {
                let assignee = lock(&self.state)
                    .assignee_name(&commission)
                    .unwrap_or_else(|error| {
                        warn!(%error, commission = %commission.id, "commission assignee alias unread");
                        None
                    });
                let unread = self.take_back_mail(&commission).await;
                let delivery = outcome_delivery(&commission, (assignee, unread), &self.hub);
                let receipt = self
                    .mail_requester(&commission, delivery)
                    .await
                    .into_receipt();
                if outcome_waits(&receipt) {
                    waiting = true;
                    continue;
                }
                if receipt.status != STATUS_QUEUED {
                    warn!(
                        reason = receipt.reason.as_deref().unwrap_or_default(),
                        commission = %commission.id,
                        "commission outcome refused"
                    );
                }
                let id = commission.id;
                if let Err(failure) =
                    commissions(ledger, move |log| log.commissions().outcome_mailed(&id)).await
                {
                    warn!(reason = %failure.reason(), commission = %id, "commission outcome not marked mailed");
                    waiting = true;
                }
            }
            if waiting || !more {
                return waiting;
            }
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

    /// Fails every commission past its deadline or whose request is lost,
    /// takes back the leases on them, and mails every requester the outcome
    /// it is owed. Answers when to look again: the next deadline, or sooner
    /// while an outcome waits.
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
            self.inbox_changed();
        }
        if self.mail_outcomes().await {
            let retry = now.saturating_add(SWEEP_RETRY_MS);
            return Some(next.map_or(retry, |next| next.min(retry)));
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

    /// Up to `limit` requests that wait for the owner's approval, newest
    /// first, and how many wait in all.
    pub async fn awaiting_approval(
        &self,
        limit: usize,
    ) -> Result<(Vec<ListedCommission>, usize), OwnerRefusal> {
        owned(self.0.ledger()?, move |log| {
            let commissions = log.commissions();
            let awaiting = CommissionQuery {
                state: Some(CommissionState::Requested),
                approval: Some(Approval::Pending),
                limit,
                ..CommissionQuery::default()
            };
            let listed = commissions.list(&awaiting)?.commissions;
            let total = commissions.count(CommissionState::Requested, Approval::Pending)?;
            Ok((listed, total))
        })
        .await
    }

    /// Up to `limit` commissions that failed or that their assignee
    /// declined, which the owner has not dismissed, newest first, and how
    /// many there are in all.
    pub async fn failed_commissions(
        &self,
        limit: usize,
    ) -> Result<(Vec<ListedCommission>, usize), OwnerRefusal> {
        owned(self.0.ledger()?, move |log| {
            log.commissions().undismissed_failures(limit)
        })
        .await
    }

    /// Takes the failed or declined commission `id` out of the owner's inbox.
    pub async fn dismiss_commission(&self, id: CommissionId) -> Result<(), OwnerRefusal> {
        let now = (self.0.options.clock)();
        owned(self.0.ledger()?, move |log| {
            if log.commissions().dismiss(&id, now)? {
                Ok(())
            } else {
                Err(CommissionError::Unknown(id))
            }
        })
        .await?;
        self.0.inbox_changed();
        Ok(())
    }

    /// Approves the request `id` at revision `expected`, which mails it to
    /// its assignee. Approval is not acceptance: the assignee still accepts it.
    pub async fn approve_commission(
        &self,
        id: CommissionId,
        expected: u32,
    ) -> Result<Commission, OwnerRefusal> {
        let now = (self.0.options.clock)();
        let ledger = self.0.ledger()?;
        let assignee = owned(ledger, move |log| load(log, id)).await?.assignee;
        let assignee = lock(&self.0.state)
            .address_of(&assignee)
            .map_err(OwnerRefusal::Unavailable)?;
        let (commission, held_mail) = owned(ledger, move |log| {
            approve_held(log, id, expected, now, assignee)
        })
        .await?;
        self.0.inbox_changed();
        self.0.release(commission, held_mail).await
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
        self.0.inbox_changed();
        self.0.owe_outcomes().await;
        Ok(rejected)
    }

    /// Sends the assignee of commission `id`, at revision `expected`, the
    /// owner's guidance `text`, which skips the assignee's screening and may
    /// `interrupt` its step. Answers the note, whose interrupt is off when
    /// the commission was accepted but not yet in progress.
    pub async fn guide_commission(
        &self,
        id: CommissionId,
        expected: u32,
        text: String,
        interrupt: bool,
    ) -> Result<(Commission, CommissionNote), OwnerRefusal> {
        let guide = Guide {
            author: None,
            name: OWNER_SENDER.into(),
            node: self.0.hub.clone(),
        };
        let guided = self
            .0
            .guide(id, Some(expected), guide, (text, interrupt))
            .await?;
        Ok((guided.commission, guided.note))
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
        self.0.inbox_changed();
        self.0.owe_outcomes().await;
        Ok(cancelled)
    }
}

/// Whether the queued `delivery` is about the commission `id`.
fn is_about(delivery: &str, id: CommissionId) -> bool {
    serde_json::from_str::<Delivery>(delivery)
        .is_ok_and(|delivery| delivery.commission.is_some_and(|tag| tag.id == id))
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
/// long as `router` lives. A new deadline or mail given up on wakes it early.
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

    use caudra_config::{InboundPolicy, MessagingConfig};
    use caudra_hooks::event::CommissionOutcome;
    use caudra_providers::Message;
    use caudra_storage::StateDir;
    use caudra_storage::agents::{
        AgentBudget, AgentDefinition, ConversationBinding, DEFAULT_MAX_HOPS, Revision, WakeLimits,
    };
    use caudra_storage::chains::{ChainStamp, DAY_MS, LinkRecipient, MailLink, Spend, SpendReport};
    use caudra_storage::commission_spans::SpanKind;
    use caudra_storage::id::{AgentId, CommissionId, SessionId};
    use caudra_storage::messages::{
        Approval, COMMISSION_RETENTION_MS, CommissionError, CommissionState, DEADLINE_EXCEEDED,
        GUIDANCE_TOO_FAST, GUIDANCE_UNREAD, HistoryChannel, INTERRUPT_UNREAD, LEASE_MS,
        LONG_GUIDANCE, LONG_REPORT, MAX_GUIDANCE_BYTES, MAX_GUIDANCE_PER_MINUTE, MAX_REPORT_BYTES,
        MAX_REPORTS, MAX_REPORTS_PER_MINUTE, MAX_UNREAD_GUIDANCE, MessageRecipient, NewCommission,
        NewMessage, REPORTS_EXHAUSTED, REPORTS_TOO_FAST, ReportKind, Requested,
    };
    use caudra_storage::sessions::StoredPeerControls;
    use caudra_storage::spaces::GENERAL;
    use event_listener::Event;
    use futures_lite::future;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::super::super::commission::{
        CommissionAnswer, CommissionOp, CommissionRead, GuidanceFrom, INTERRUPT_DOWNGRADED,
        NOT_HELD, RequestedCommission,
    };
    use super::super::super::history::STOPPED as HISTORY_STOPPED;
    use super::super::super::ledger::{LedgerFailure, picked};
    use super::super::super::mail::{MailFuture, SenderNode};
    use super::super::super::tests::{Recorder, descriptor, directory, observe};
    use super::super::super::{
        Delivery, FinishedCommission, INTERRUPTED_BY_GUIDANCE, MessageKey, PeerAudience,
        PeerDescriptor, PeerHost, PeerSession, Route, STATUS_HELD, STATUS_QUEUED, SendOrigin,
        handle_address, lock, message_name, push_roster, token, unsaved_spans, wall_ms,
    };
    use super::super::budget::CHAIN_TURNS_SPENT;
    use super::super::command::NO_HUB_HISTORY;
    use super::super::{
        Budgets, HOP_LIMIT, HOST_LINKED, HUB_STORE, HubHistory, MailRouter, MailStore,
        MemoryMailStore, RouterOptions, WakeHost, WakeRequest, WakeSender, attach_remote,
        usd_micros,
    };
    use super::{
        AWAITING_APPROVAL, CANCELLED_BY_OWNER, CANCELLED_BY_REQUESTER, GUIDE_REQUESTER_ONLY,
        INTERRUPT_COOLDOWN_MS, INTERRUPT_COOLING, OUTCOME_PART, OUTCOME_SENDER, OWNER_SENDER,
        OwnerRefusal, REQUESTER_ONLY, UNREAD_GUIDANCE_LABEL, agent_address, approve_held,
        commission_route, commissions, derived_token, outcome_delivery,
    };

    const HUB_NODE: &str = "hub";
    const LOCATED_AT_CLAIM: &str = "the claim must locate the attempt on the assignee's machine";
    const NODES: [&str; 2] = ["laptop", "desktop"];
    const REQUESTING: usize = 0;
    const WORKING: usize = 1;
    const REQUESTER: &str = "peer_planner";
    const ASSIGNEE: &str = "peer_builder";
    const REQUESTER_TITLE: &str = "Fix login bug";
    const REQUESTER_TITLED: &str = "peer_fix-login-bug";
    const SECOND_REQUESTER_TITLED: &str = "peer_fix-login-bug-2";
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
    const SAME_RECEIPT: &str = "a repeat must answer the receipt of the first request's mail";
    const MAILED_ONCE: &str = "a request the hub recorded must reach the queue exactly once";
    const STOPPED: &str = "losing a commission must ask once for the turn working on it to stop";
    const LATE_REPORT: &str = "the hub must refuse a report under a voided lease";
    const NOT_MAILED: &str = "a request awaiting approval must not reach its assignee";
    const WAKE_WITHIN_BUDGET: &str =
        "a report must wake an offline requester only within its budget";
    const SUPPRESSED_HOLDS: &str = "a report whose wake the budget refused must stay queued";
    const EVERY_REPORT_NOTED: &str = "the hub must note every report it coalesced";
    const OUTCOME_OWED: &str = "an outcome the queue refused must stay owed, not queued";
    /// Keeps a commission within the reports it takes a minute.
    const REPORT_SPACING_MS: u64 = 15_001;
    /// More report rounds than a chain has hops.
    const ROUNDS: usize = 12;
    const GUIDANCE: &str = "Pin the toolchain instead";
    /// Keeps guidance within what a commission takes a minute.
    const GUIDANCE_SPACING_MS: u64 = 30_001;
    const KEPT_LEASE: &str = "an interrupt must stop only the step and keep the lease";
    const TAKEN_BACK: &str =
        "the hub must take back what it still queues for the assignee once the commission finished";
    const SPANNED: &str = "a claim must open the span, only a turn after an ended one resumes it, and its end must close it";
    const REQUESTER_OBSERVES: &str =
        "only the requester must observe how its commission finished, once";

    /// Two instances on machines of their own, linked to one hub whose clock
    /// only the test turns: a requester on one, its assignee on the other.
    struct Fixture {
        _hub_directory: TempDir,
        directories: [TempDir; 2],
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
                directories,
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

        /// A commission the assignee accepted but holds no lease on yet.
        async fn accepted(&self) -> CommissionId {
            let id = self.request(TEXT, None).await.unwrap().commission.id;
            next_message(&self.assignee).await;
            let accepting = self
                .assignee
                .ledger()
                .commission(CommissionOp::Accept { commission: id });
            let accepted = picked(accepting.await, |answer| match answer {
                CommissionAnswer::Commission { commission } => Some(*commission),
                _ => None,
            })
            .unwrap();
            assert_eq!(accepted.state, CommissionState::Accepted);
            id
        }

        /// The owner's guidance on `id` at its current revision.
        async fn owner_guides(
            &self,
            id: CommissionId,
            interrupt: bool,
        ) -> Result<bool, OwnerRefusal> {
            let revision = self.hub.commission(id).await.unwrap().commission.revision;
            self.hub
                .guide_commission(id, revision, GUIDANCE.into(), interrupt)
                .await
                .map(|(_, note)| note.interrupt)
        }

        /// Turns the clock `by` in steps the assignee's lease outlives.
        async fn advance_holding(&self, by: u64) {
            let token = token_of(&self.assignee);
            for _ in 0..by.div_ceil(LEASE_MS / 2) {
                self.advance(LEASE_MS / 2);
                assert!(self.assignee.renew_commission(&token).await);
            }
        }

        /// Rows the hub ever queued.
        fn queued_rows(&self) -> i64 {
            lock(&self.hub.0.state).store.next_id
        }

        /// Records the requester's request as the hub does, then stops as a crash before the
        /// hub queues its mail would: the commission, and the request mail's id.
        async fn recorded_unmailed(&self) -> (CommissionId, String) {
            let (requester, assignee) = (self.agent(REQUESTER), self.agent(ASSIGNEE));
            let address = agent_address(ASSIGNEE, &assignee);
            let mut delivery = Delivery {
                message_id: message_name().unwrap(),
                issued_ms: wall_ms(),
                target: address.clone(),
                sender: lock(&self.requester.0.state)
                    .sender(&self.requester.0.route, &SendOrigin::Session),
                text: TEXT.into(),
                reply_to: None,
                reply_sender: None,
                audience: PeerAudience::Direct,
                cause: None,
                chain: None,
                commission: None,
                thread: None,
                quiet: false,
            };
            delivery.sender.node = Some(node(REQUESTING));
            let message_id = delivery.message_id.clone();
            let now = self.now();
            let new = NewCommission {
                requester,
                requester_route: agent_address(REQUESTER, &requester),
                assignee,
                key: KEY.into(),
                target: handle_address(ASSIGNEE),
                request: delivery.history_entry(now),
                recipient: MessageRecipient {
                    session: address,
                    name: None,
                    handle: None,
                    space: None,
                },
                deadline_ms: None,
                held_mail: None,
                chain: Some(ChainStamp {
                    chain_id: CHAIN.into(),
                    hop: 0,
                }),
                mail_row: None,
            };
            let ledger = self.hub.0.ledger().unwrap();
            let requested = commissions(ledger, move |log| log.commissions().request(&new, now))
                .await
                .unwrap();
            let Requested::Created(commission) = requested else {
                panic!("a fresh key replayed");
            };
            (commission.id, message_id)
        }

        /// Messages the hub's history recorded that `matches`.
        async fn recorded(&self, matches: fn(&NewMessage) -> bool) -> usize {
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
            self.define_as(ASSIGNEE, inbound, budget)
        }

        /// [`Self::define`] for the agent `alias` names.
        fn define_as(&self, alias: &str, inbound: &str, budget: Option<AgentBudget>) -> AgentId {
            let agent = self.agent(alias);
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
                        limits: Default::default(),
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
        let session = registered(host, cwd, handle).await;
        session.commissions(LISTED).await.unwrap();
        session
    }

    /// A session the hub granted `handle`, its roster sent to the hub.
    async fn registered(host: &PeerHost, cwd: &Path, handle: &str) -> PeerSession {
        let descriptor = descriptor(cwd, InboundPolicy::Auto);
        host.reserve_handle(descriptor.session_id, handle, GENERAL)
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
        session
    }

    /// A read the hub was reached for but cannot serve, because it keeps no history or its
    /// history failed, is refused at once rather than read as lost, so no wait outlasts it.
    #[test_case(false, NO_HUB_HISTORY ; "a_hub_without_history")]
    #[test_case(true, HISTORY_STOPPED ; "a_history_that_failed")]
    fn a_read_the_hub_cannot_serve_is_not_lost(kept: bool, reason: &str) {
        smol::block_on(async {
            let machine = directory();
            let hub_node = SenderNode {
                id: HUB_NODE.into(),
                label: HUB_NODE.into(),
            };
            let (store, options) = (MemoryMailStore::default(), RouterOptions::default());
            let hub = match kept {
                true => MailRouter::with_history(store, hub_node, options, HubHistory::stopped()),
                false => MailRouter::new(store, hub_node, options),
            };
            let host = PeerHost::unlinked_in(machine.path().to_owned(), Arc::default()).unwrap();
            attach_remote(&hub, &host, node(REQUESTING)).unwrap();
            let session = registered(&host, machine.path(), REQUESTER).await;

            let read = session
                .awaited_commission(CommissionId::generate())
                .await
                .unwrap_err();

            assert_eq!(read, CommissionRead::Refused(reason.to_owned()));
        });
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
            let claimed = fixture.assignee.accept_commission(id).await.unwrap();
            assert_eq!(fixture.assignee.held_commission(), Some(id));
            let live = claimed.live.as_deref().unwrap();
            assert_eq!(
                (
                    live.node.as_str(),
                    live.session.clone(),
                    live.attempt,
                    live.finished_ms
                ),
                (
                    NODES[WORKING],
                    fixture.assignee.session_id().to_string(),
                    1,
                    None
                ),
                "{LOCATED_AT_CLAIM}"
            );
            let noted = fixture
                .assignee
                .report_commission(id, ReportKind::Progress, NOTE)
                .await
                .unwrap();
            assert_eq!(noted.progress.as_deref(), Some(NOTE));
            let report = next_message(&fixture.requester).await;
            let tag = report.peer_event.unwrap().commission.unwrap();
            assert_eq!(
                (tag.report.as_deref(), tag.outcome),
                (Some(ReportKind::Progress.as_str()), None)
            );
            let done = fixture
                .assignee
                .complete_commission(id, RESULT, vec![EVIDENCE.into()])
                .await
                .unwrap();
            assert_eq!(done.state, CommissionState::Completed);
            assert_eq!(fixture.assignee.held_commission(), None);
            let ended = done.live.as_deref().unwrap();
            assert!(ended.finished_ms.is_some_and(|at| at >= live.claimed_ms));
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
    fn a_requester_without_an_alias_is_named_by_the_hub_and_its_outcome_reaches_it() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let host = &fixture.hosts[REQUESTING];
            let unnamed = host
                .register(descriptor(
                    fixture.directories[REQUESTING].path(),
                    InboundPolicy::Auto,
                ))
                .unwrap();
            if let Some((link, Some(pushed))) = host.0.mail() {
                push_roster(&Arc::downgrade(&host.0), link.as_ref(), &pushed).await;
            }
            assert_eq!(unnamed.handle(), None);
            let requested = unnamed
                .request_commission(&handle_address(ASSIGNEE), TEXT, KEY, None)
                .await
                .unwrap();
            let alias = requested.alias.expect("the hub must name the requester");
            assert_eq!(unnamed.handle().as_deref(), Some(alias.as_str()));
            let id = requested.commission.id;
            next_message(&fixture.assignee).await;
            fixture.assignee.accept_commission(id).await.unwrap();
            fixture
                .assignee
                .complete_commission(id, RESULT, Vec::new())
                .await
                .unwrap();
            let outcome = next_message(&unnamed).await;
            let tag = outcome.peer_event.unwrap().commission.unwrap();
            assert_eq!(
                (tag.id, tag.outcome.as_deref()),
                (id.to_string(), Some(CommissionState::Completed.as_str()))
            );
            let again = unnamed
                .request_commission(&handle_address(ASSIGNEE), OTHER_TEXT, OTHER_TEXT, None)
                .await
                .unwrap();
            assert!(
                again.alias.as_ref().is_none_or(|named| *named == alias),
                "{again:?}"
            );
            assert_eq!(unnamed.handle().as_deref(), Some(alias.as_str()));
        });
    }

    #[test_case(false, REQUESTER_TITLED ; "free_title")]
    #[test_case(true, SECOND_REQUESTER_TITLED ; "title_pinned_elsewhere")]
    fn name_requester_derives_from_roster_title(pinned_elsewhere: bool, expected: &str) {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let working = (&fixture.hosts[WORKING], fixture.directories[WORKING].path());
            let _holder = match pinned_elsewhere {
                true => Some(named(working.0, working.1, REQUESTER_TITLED).await),
                false => None,
            };
            let host = &fixture.hosts[REQUESTING];
            let unnamed = host
                .register(PeerDescriptor {
                    name: REQUESTER_TITLE.into(),
                    ..descriptor(fixture.directories[REQUESTING].path(), InboundPolicy::Auto)
                })
                .unwrap();
            if let Some((link, Some(pushed))) = host.0.mail() {
                push_roster(&Arc::downgrade(&host.0), link.as_ref(), &pushed).await;
            }
            let requested = unnamed
                .request_commission(&handle_address(ASSIGNEE), TEXT, KEY, None)
                .await
                .unwrap();
            assert_eq!(requested.alias.as_deref(), Some(expected));
        });
    }

    #[test]
    fn a_replayed_key_answers_its_first_commission_and_another_request_under_it_is_refused() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let first = fixture.request(TEXT, None).await.unwrap();
            let queued = fixture.queued_rows();
            let replayed = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(replayed.commission.id, first.commission.id);
            assert_eq!(
                replayed.receipt.map(|receipt| receipt.message_id),
                first.receipt.map(|receipt| receipt.message_id),
                "{SAME_RECEIPT}"
            );
            assert_eq!(fixture.queued_rows(), queued, "{ONE_REQUEST}");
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

    /// A hub that stopped after it recorded a request and before it queued the request's mail
    /// queues that mail when the requester repeats the request, under its first message id,
    /// and never again.
    #[test]
    fn a_repeat_mails_a_request_a_crash_kept_from_the_queue_once() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let (id, message_id) = fixture.recorded_unmailed().await;
            let queued = fixture.queued_rows();

            let repeated = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(repeated.commission.id, id);
            let receipt = repeated.receipt.unwrap();
            assert_eq!(
                (receipt.status.as_str(), receipt.message_id.as_str()),
                (STATUS_QUEUED, message_id.as_str()),
                "{SAME_RECEIPT}"
            );
            let request = next_message(&fixture.assignee).await;
            let tag = request.peer_event.unwrap().commission.unwrap();
            assert_eq!(tag.id, id.to_string());
            assert_eq!(fixture.queued_rows(), queued + 1, "{MAILED_ONCE}");

            let again = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(again.commission.id, id);
            assert_eq!(fixture.queued_rows(), queued + 1, "{MAILED_ONCE}");
        });
    }

    /// What happens to a request before its repeat arrives.
    enum Between {
        ApprovalRequired,
        ApprovalDropped,
        Pruned,
    }

    /// A repeat answers what the first request answered and makes no commission: the owner's
    /// approval setting is no part of the request, so changing it between two attempts answers
    /// what the first answered, held or mailed, and so does a repeat of a pruned commission.
    #[test_case(Between::ApprovalRequired ; "approval_required_after_the_first")]
    #[test_case(Between::ApprovalDropped ; "approval_dropped_after_the_first")]
    #[test_case(Between::Pruned ; "pruned_after_the_first")]
    fn a_repeat_answers_what_the_first_answered(between: Between) {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let policies = match between {
                Between::ApprovalRequired => Some([ACCEPT, HOLD]),
                Between::ApprovalDropped => Some([HOLD, ACCEPT]),
                Between::Pruned => None,
            };
            if let Some([first_policy, _]) = policies {
                fixture.define(first_policy, None);
            }
            let first = fixture.request(TEXT, None).await.unwrap();
            match policies {
                Some([_, then_policy]) => {
                    fixture.define(then_policy, None);
                }
                None => {
                    fixture
                        .requester
                        .cancel_commission(first.commission.id, REASON)
                        .await
                        .unwrap();
                    let pruned_ms = fixture.now() + COMMISSION_RETENTION_MS + 1;
                    let ledger = fixture.hub.0.ledger().unwrap();
                    commissions(ledger, move |log| log.commissions().prune(pruned_ms))
                        .await
                        .unwrap();
                }
            }
            let queued = fixture.queued_rows();

            let repeated = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(
                (repeated.commission, repeated.receipt),
                (first.commission, first.receipt),
                "{SAME_RECEIPT}"
            );
            assert_eq!(fixture.queued_rows(), queued, "{ONE_REQUEST}");
        });
    }

    /// A repeat that arrives once the owner's approval is stored, and before the approval
    /// mails the request, mails it; the approval's own mailing then finds it queued.
    #[test]
    fn an_approved_request_a_repeat_mailed_first_is_queued_once() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            fixture.define(HOLD, None);
            let first = fixture.request(TEXT, None).await.unwrap();
            let queued = fixture.queued_rows();
            let (id, revision, now) = (
                first.commission.id,
                first.commission.revision,
                fixture.now(),
            );
            let ledger = fixture.hub.0.ledger().unwrap();
            let (approved, held_mail) = commissions(ledger, move |log| {
                approve_held(log, id, revision, now, (GENERAL, None))
            })
            .await
            .unwrap();

            let repeated = fixture.request(TEXT, None).await.unwrap();
            assert_eq!(repeated.receipt, first.receipt, "{SAME_RECEIPT}");
            assert_eq!(fixture.queued_rows(), queued + 1, "{MAILED_ONCE}");
            fixture.hub.0.release(approved, held_mail).await.unwrap();
            assert_eq!(fixture.queued_rows(), queued + 1, "{MAILED_ONCE}");
        });
    }

    #[test]
    fn nonparty_commission_actions_are_unknown() {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            let outsider = named(
                &fixture.hosts[REQUESTING],
                fixture.directories[REQUESTING].path(),
                "peer_outsider",
            )
            .await;
            let original = fixture.requester.commission(id).await.unwrap();
            let queued = fixture.queued_rows();
            assert!(outsider.commissions(1).await.unwrap().is_empty());
            for commission in [id, CommissionId::generate()] {
                let unknown = CommissionError::Unknown(commission).to_string();
                for op in [
                    CommissionOp::Show { commission },
                    CommissionOp::Accept { commission },
                    CommissionOp::Decline {
                        commission,
                        reason: REASON.into(),
                    },
                    CommissionOp::Claim { commission },
                    CommissionOp::Renew {
                        commission,
                        token: KEY.into(),
                    },
                    CommissionOp::Progress {
                        commission,
                        token: KEY.into(),
                        kind: ReportKind::Question,
                        note: TEXT.into(),
                    },
                    CommissionOp::Complete {
                        commission,
                        token: KEY.into(),
                        result: RESULT.into(),
                        evidence: Vec::new(),
                    },
                    CommissionOp::Fail {
                        commission,
                        token: KEY.into(),
                        reason: REASON.into(),
                    },
                    CommissionOp::Cancel {
                        commission,
                        reason: REASON.into(),
                    },
                    CommissionOp::Guide {
                        commission,
                        text: GUIDANCE.into(),
                        interrupt: false,
                    },
                ] {
                    let result = outsider.ledger().commission(op).await;
                    assert_eq!(picked(result, |_| Some(())).unwrap_err(), unknown);
                }
            }
            assert_eq!(fixture.requester.commission(id).await.unwrap(), original);
            assert_eq!(fixture.queued_rows(), queued);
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
                    thread: None,
                    quiet: false,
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
            fixture
                .assignee
                .report_commission(id, ReportKind::Question, NOTE)
                .await
                .unwrap();
            next_message(&fixture.requester).await;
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

    #[test_case(SpanKind::Finish; "finish")]
    #[test_case(SpanKind::Revoke; "revoke")]
    #[test_case(SpanKind::Release; "release")]
    fn a_held_commission_marks_its_span_from_claim_to_how_it_ended(ending: SpanKind) {
        smol::block_on(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.assignee.resume_commission();
            fixture.assignee.end_turn();
            fixture.assignee.resume_commission();
            fixture.assignee.resume_commission();
            match ending {
                SpanKind::Finish => {
                    fixture
                        .assignee
                        .complete_commission(id, RESULT, Vec::new())
                        .await
                        .unwrap();
                }
                SpanKind::Revoke => {
                    let running = fixture.hub.commission(id).await.unwrap().commission;
                    fixture
                        .hub
                        .cancel_commission(id, running.revision, REASON)
                        .await
                        .unwrap();
                    lost_once(&fixture.assignee, CANCELLED_BY_OWNER).await;
                }
                _ => fixture.assignee.close(),
            }

            let marked: Vec<_> = unsaved_spans(fixture.assignee.session_id())
                .iter()
                .map(|span| (span.commission, span.attempt, span.kind))
                .collect();
            assert_eq!(
                marked,
                [
                    (id, 1, SpanKind::Claim),
                    (id, 1, SpanKind::Resume),
                    (id, 1, ending)
                ],
                "{SPANNED}"
            );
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

    /// Reports on `id` under `token` as the session would, past its own checks.
    async fn report_with(
        session: &PeerSession,
        id: CommissionId,
        token: String,
    ) -> Result<(), String> {
        let reporting = session.ledger().commission(CommissionOp::Progress {
            commission: id,
            token,
            kind: ReportKind::Progress,
            note: NOTE.into(),
        });
        picked(reporting.await, |_| Some(()))
    }

    /// Waits until a message waits to wake `session`.
    async fn pending(session: &PeerSession) {
        loop {
            let changed = session.notified();
            if session.has_pending() {
                return;
            }
            changed.await;
        }
    }

    /// The texts of the mail the hub queues for the requester from `id`'s route.
    fn queued_reports(fixture: &Fixture, id: CommissionId) -> Vec<String> {
        let requester = fixture.agent(REQUESTER);
        let route = commission_route(&id).target();
        lock(&fixture.hub.0.state)
            .store
            .queued(&requester)
            .unwrap()
            .into_iter()
            .filter(|row| row.mail.sender_route == route)
            .map(|row| {
                serde_json::from_str::<Delivery>(&row.mail.delivery)
                    .unwrap()
                    .text
            })
            .collect()
    }

    /// The texts of the mail the hub queues for the assignee from `id`'s route.
    fn queued_guidance(fixture: &Fixture, id: CommissionId) -> Vec<String> {
        let assignee = fixture.agent(ASSIGNEE);
        let route = commission_route(&id).target();
        lock(&fixture.hub.0.state)
            .store
            .queued(&assignee)
            .unwrap()
            .into_iter()
            .filter(|row| row.mail.sender_route == route)
            .map(|row| {
                serde_json::from_str::<Delivery>(&row.mail.delivery)
                    .unwrap()
                    .text
            })
            .collect()
    }

    /// The chain position the hub gave the requester's mail `message_id` from `id`'s route.
    fn requester_stamp(fixture: &Fixture, id: CommissionId, message_id: &str) -> ChainStamp {
        let requester = LinkRecipient::Agent(fixture.agent(REQUESTER));
        lock(&fixture.hub.0.state)
            .store
            .linked(&requester, &commission_route(&id).target(), message_id)
            .unwrap()
            .unwrap()
            .stamp
    }

    #[test_case(ReportKind::Progress; "progress")]
    #[test_case(ReportKind::Question; "question")]
    #[test_case(ReportKind::Blocked; "blocked")]
    fn a_report_wakes_the_live_requester_as_mail_from_the_assignees_machine(kind: ReportKind) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;

            fixture
                .assignee
                .report_commission(id, kind, NOTE)
                .await
                .unwrap();

            pending(&fixture.requester).await;
            let report = next_message(&fixture.requester).await;
            let event = report.peer_event.unwrap();
            assert_eq!(
                (
                    event.sender_name.as_str(),
                    event.sender_machine.as_deref(),
                    event.reply_target.as_str()
                ),
                (handle_address(ASSIGNEE).as_str(), Some(NODES[WORKING]), "")
            );
            let tag = event.commission.unwrap();
            assert_eq!(
                (tag.id, tag.report.as_deref()),
                (id.to_string(), Some(kind.as_str()))
            );
            let (_, notes) = fixture.requester.shown_commission(id).await.unwrap();
            assert_eq!(
                notes
                    .iter()
                    .map(|note| (note.kind, note.body.as_str()))
                    .collect::<Vec<_>>(),
                [(kind.into(), NOTE)]
            );
        }));
    }

    #[test_case(false; "within_its_budget")]
    #[test_case(true; "its_budget_spent")]
    fn a_report_wakes_an_offline_persistent_requester_only_as_its_budget_allows(spent: bool) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.requester.close();
            let budget = AgentBudget {
                daily_usd: Some(DAILY_USD),
                ..AgentBudget::default()
            };
            let requester = fixture.define_as(REQUESTER, ACCEPT, Some(budget));
            if spent {
                let now = fixture.now();
                lock(&fixture.hub.0.state)
                    .store
                    .report(
                        &SpendReport {
                            turn_key: token().unwrap(),
                            agent: Some(requester),
                            chain_id: None,
                            spend: Spend {
                                micros: usd_micros(DAILY_USD),
                                turns: 1,
                            },
                        },
                        now,
                    )
                    .unwrap();
            }
            let (woken, wakes) = flume::unbounded();
            fixture.hub.set_wake_host(
                Arc::new(WakeProbe(woken)),
                Some(Arc::new(Budgets::default())),
            );

            fixture
                .assignee
                .report_commission(id, ReportKind::Question, NOTE)
                .await
                .unwrap();

            let pin = lock(&fixture.hub.0.state)
                .store
                .pin(REQUESTER)
                .unwrap()
                .unwrap();
            let retried = fixture.hub.0.request_wake(&pin).await;
            if spent {
                assert!(!retried && wakes.is_empty(), "{WAKE_WITHIN_BUDGET}");
                assert_eq!(queued_reports(&fixture, id), [NOTE], "{SUPPRESSED_HOLDS}");
            } else {
                assert_eq!(wakes.recv_async().await, Ok(requester));
            }
        }));
    }

    #[test]
    fn a_report_under_a_voided_lease_is_refused_and_noted_nowhere() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            let token = token_of(&fixture.assignee);
            fixture
                .requester
                .cancel_commission(id, REASON)
                .await
                .unwrap();
            lost_once(&fixture.assignee, CANCELLED_BY_REQUESTER).await;

            assert!(
                report_with(&fixture.assignee, id, token).await.is_err(),
                "{LATE_REPORT}"
            );

            assert_eq!(
                fixture
                    .assignee
                    .report_commission(id, ReportKind::Progress, NOTE)
                    .await
                    .unwrap_err(),
                NOT_HELD
            );
            assert!(fixture.hub.commission(id).await.unwrap().notes.is_empty());
            assert!(queued_reports(&fixture, id).is_empty());
        }));
    }

    #[test_case(1, MAX_REPORT_BYTES + 1, 0, CommissionError::Invalid(LONG_REPORT).to_string(); "too_long")]
    #[test_case(MAX_REPORTS_PER_MINUTE + 1, NOTE.len(), 0, REPORTS_TOO_FAST.to_owned(); "too_fast")]
    #[test_case(MAX_REPORTS + 1, NOTE.len(), REPORT_SPACING_MS, REPORTS_EXHAUSTED.to_owned(); "too_many")]
    fn a_report_past_its_caps_is_refused_at_the_hub(
        reports: usize,
        bytes: usize,
        spacing_ms: u64,
        refusal: String,
    ) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.hub.set_paused(true).unwrap();
            let token = token_of(&fixture.assignee);
            let note = "n".repeat(bytes);
            let mut last = Ok(());
            for _ in 0..reports {
                fixture.advance(spacing_ms);
                assert!(fixture.assignee.renew_commission(&token).await);
                last = fixture
                    .assignee
                    .report_commission(id, ReportKind::Question, &note)
                    .await
                    .map(drop);
            }

            assert_eq!(last.unwrap_err(), refusal);
            assert_eq!(queued_reports(&fixture, id).len(), reports - 1);
        }));
    }

    #[test_case(&[ReportKind::Progress, ReportKind::Progress], &[1]; "progress_replaces_progress")]
    #[test_case(&[ReportKind::Question, ReportKind::Question], &[0, 1]; "questions_never_coalesce")]
    #[test_case(&[ReportKind::Blocked, ReportKind::Progress, ReportKind::Progress], &[0, 2]; "a_blocker_stays")]
    #[test_case(&[ReportKind::Progress, ReportKind::Question, ReportKind::Progress], &[0, 1, 2]; "a_question_keeps_the_order")]
    fn a_newer_progress_report_replaces_the_one_queued_at_the_hub(
        kinds: &[ReportKind],
        kept: &[usize],
    ) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.hub.set_paused(true).unwrap();

            for (index, kind) in kinds.iter().enumerate() {
                fixture
                    .assignee
                    .report_commission(id, *kind, &index.to_string())
                    .await
                    .unwrap();
            }

            assert_eq!(
                queued_reports(&fixture, id),
                kept.iter().map(ToString::to_string).collect::<Vec<_>>()
            );
            assert_eq!(
                fixture.hub.commission(id).await.unwrap().notes.len(),
                kinds.len(),
                "{EVERY_REPORT_NOTED}"
            );
        }));
    }

    #[test]
    fn reports_and_the_outcome_stay_at_the_requests_hop_through_many_rounds() {
        smol::block_on(Box::pin(async {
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
                        hop: DEFAULT_MAX_HOPS - 1,
                    },
                    created_ms: now,
                })
                .unwrap();
            lock(&fixture.requester.0.state).cause = Some(MessageKey {
                sender_route,
                message_id: CAUSE.into(),
            });
            let id = fixture.running(None).await;
            let stamp = fixture
                .hub
                .commission(id)
                .await
                .unwrap()
                .commission
                .chain
                .unwrap();
            assert_eq!(stamp.hop, DEFAULT_MAX_HOPS);
            let token = token_of(&fixture.assignee);

            for round in 0..ROUNDS {
                fixture.advance(REPORT_SPACING_MS);
                assert!(fixture.assignee.renew_commission(&token).await);
                fixture
                    .assignee
                    .report_commission(id, ReportKind::Question, &round.to_string())
                    .await
                    .unwrap();
                next_message(&fixture.requester).await;
                let shown = fixture.hub.commission(id).await.unwrap();
                let message_id = &shown.notes.last().unwrap().message_id;
                assert_eq!(requester_stamp(&fixture, id, message_id), stamp);
            }
            fixture
                .assignee
                .complete_commission(id, RESULT, Vec::new())
                .await
                .unwrap();
            next_message(&fixture.requester).await;
            let outcome = derived_token(&id, OUTCOME_PART);
            assert_eq!(requester_stamp(&fixture, id, &outcome), stamp);
        }));
    }

    #[test]
    fn a_report_on_a_chain_past_its_budget_is_refused() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.define_as(
                REQUESTER,
                ACCEPT,
                Some(AgentBudget {
                    chain_turns: Some(1),
                    ..AgentBudget::default()
                }),
            );
            let (woken, _wakes) = flume::unbounded();
            fixture.hub.set_wake_host(
                Arc::new(WakeProbe(woken)),
                Some(Arc::new(Budgets::default())),
            );
            let chain = fixture
                .hub
                .commission(id)
                .await
                .unwrap()
                .commission
                .chain
                .unwrap();
            let now = fixture.now();
            lock(&fixture.hub.0.state)
                .store
                .report(
                    &SpendReport {
                        turn_key: token().unwrap(),
                        agent: None,
                        chain_id: Some(chain.chain_id),
                        spend: Spend {
                            micros: 0,
                            turns: 1,
                        },
                    },
                    now,
                )
                .unwrap();

            let refused = fixture
                .assignee
                .report_commission(id, ReportKind::Question, NOTE)
                .await
                .unwrap_err();

            assert_eq!(refused, CHAIN_TURNS_SPENT);
            assert!(fixture.hub.commission(id).await.unwrap().notes.is_empty());
        }));
    }

    #[test]
    fn mail_the_hub_store_cannot_queue_fails_rather_than_reads_as_link_loss() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            let commission = fixture.hub.commission(id).await.unwrap().commission;
            let alias = Some(ASSIGNEE.to_owned());
            let delivery = outcome_delivery(&commission, (alias, 0), fixture.hub.hub());
            lock(&fixture.hub.0.state).store.full = true;

            let mailed = fixture.hub.0.mail_requester(&commission, delivery).await;

            assert_eq!(mailed.failure(), LedgerFailure::failed(HUB_STORE));
        }));
    }

    #[test]
    fn an_outcome_the_queue_could_not_take_is_mailed_once_after_a_crash() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.hub.set_paused(true).unwrap();
            lock(&fixture.hub.0.state).store.full = true;
            let finished = fixture
                .assignee
                .complete_commission(id, RESULT, Vec::new())
                .await
                .unwrap();
            assert!(queued_reports(&fixture, id).is_empty(), "{OUTCOME_OWED}");
            lock(&fixture.hub.0.state).store.full = false;
            let alias = Some(ASSIGNEE.to_owned());
            let delivery = outcome_delivery(&finished, (alias, 0), fixture.hub.hub());
            let queued = fixture.hub.0.mail_requester(&finished, delivery).await;
            assert_eq!(queued.receipt().status, STATUS_QUEUED);

            assert!(!fixture.hub.0.mail_outcomes().await);

            assert_eq!(queued_reports(&fixture, id).len(), 1, "{ONE_MAIL}");
            if let Some(drain) = fixture.hub.set_paused(false).unwrap() {
                smol::spawn(drain).detach();
            }
            let outcome = next_message(&fixture.requester).await;
            let tag = outcome.peer_event.unwrap().commission.unwrap();
            assert_eq!(
                (tag.id, tag.outcome.as_deref()),
                (id.to_string(), Some(CommissionState::Completed.as_str()))
            );
            assert_eq!(
                fixture
                    .recorded(|message| message.sender.name == OUTCOME_SENDER)
                    .await,
                1,
                "{ONE_MAIL}"
            );
        }));
    }

    #[test_case(false; "accepted")]
    #[test_case(true; "in_progress")]
    fn requester_guidance_reaches_the_assignee_from_the_requesters_machine(running: bool) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = if running {
                fixture.running(None).await
            } else {
                fixture.accepted().await
            };

            let guided = fixture
                .requester
                .guide_commission(id, GUIDANCE, true)
                .await
                .unwrap();

            assert_eq!(guided.note.interrupt, running);
            assert_eq!(
                guided.receipt.reason.as_deref() == Some(INTERRUPT_DOWNGRADED),
                !running
            );
            let guidance = next_message(&fixture.assignee).await;
            let event = guidance.peer_event.unwrap();
            assert_eq!(
                (
                    event.sender_name.as_str(),
                    event.sender_machine.as_deref(),
                    event.reply_target.as_str()
                ),
                (
                    handle_address(REQUESTER).as_str(),
                    Some(NODES[REQUESTING]),
                    ""
                )
            );
            let tag = event.commission.unwrap();
            assert_eq!(
                (tag.id, tag.guidance.as_deref()),
                (id.to_string(), Some(GuidanceFrom::Requester.as_str()))
            );
        }));
    }

    #[test]
    fn guidance_comes_only_from_the_requester_and_only_before_the_commission_finished() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;

            let from_assignee = fixture
                .assignee
                .guide_commission(id, GUIDANCE, false)
                .await
                .unwrap_err();
            fixture
                .assignee
                .complete_commission(id, RESULT, Vec::new())
                .await
                .unwrap();
            let finished = fixture
                .requester
                .guide_commission(id, GUIDANCE, false)
                .await
                .unwrap_err();

            assert_eq!(from_assignee, GUIDE_REQUESTER_ONLY);
            assert_eq!(
                finished,
                CommissionError::WrongState {
                    state: CommissionState::Completed,
                    action: "guided",
                }
                .to_string()
            );
            assert!(fixture.hub.commission(id).await.unwrap().notes.is_empty());
        }));
    }

    #[test_case(1, MAX_GUIDANCE_BYTES + 1, 0, CommissionError::Invalid(LONG_GUIDANCE).to_string(); "too_long")]
    #[test_case(MAX_GUIDANCE_PER_MINUTE + 1, NOTE.len(), 0, GUIDANCE_TOO_FAST.to_owned(); "too_fast")]
    #[test_case(MAX_UNREAD_GUIDANCE + 1, NOTE.len(), GUIDANCE_SPACING_MS, GUIDANCE_UNREAD.to_owned(); "too_much_unread")]
    fn guidance_past_its_caps_is_refused_at_the_hub(
        sent: usize,
        bytes: usize,
        spacing_ms: u64,
        refusal: String,
    ) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.accepted().await;
            fixture.hub.set_paused(true).unwrap();
            let text = "g".repeat(bytes);
            let mut last = Ok(());
            for _ in 0..sent {
                fixture.advance(spacing_ms);
                last = fixture
                    .requester
                    .guide_commission(id, &text, false)
                    .await
                    .map(drop);
            }

            assert_eq!(last.unwrap_err(), refusal);
            assert_eq!(queued_guidance(&fixture, id).len(), sent - 1);
        }));
    }

    #[test_case(false; "within_its_budget")]
    #[test_case(true; "its_budget_spent")]
    fn guidance_wakes_an_offline_persistent_assignee_only_as_its_budget_allows(spent: bool) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.accepted().await;
            fixture.assignee.close();
            let budget = AgentBudget {
                daily_usd: Some(DAILY_USD),
                ..AgentBudget::default()
            };
            let assignee = fixture.define(ACCEPT, Some(budget));
            if spent {
                let now = fixture.now();
                lock(&fixture.hub.0.state)
                    .store
                    .report(
                        &SpendReport {
                            turn_key: token().unwrap(),
                            agent: Some(assignee),
                            chain_id: None,
                            spend: Spend {
                                micros: usd_micros(DAILY_USD),
                                turns: 1,
                            },
                        },
                        now,
                    )
                    .unwrap();
            }
            let (woken, wakes) = flume::unbounded();
            fixture.hub.set_wake_host(
                Arc::new(WakeProbe(woken)),
                Some(Arc::new(Budgets::default())),
            );

            fixture
                .requester
                .guide_commission(id, GUIDANCE, false)
                .await
                .unwrap();

            let pin = lock(&fixture.hub.0.state)
                .store
                .pin(ASSIGNEE)
                .unwrap()
                .unwrap();
            let retried = fixture.hub.0.request_wake(&pin).await;
            if spent {
                assert!(!retried && wakes.is_empty(), "{WAKE_WITHIN_BUDGET}");
                assert_eq!(
                    queued_guidance(&fixture, id),
                    [GUIDANCE],
                    "{SUPPRESSED_HOLDS}"
                );
            } else {
                assert_eq!(wakes.recv_async().await, Ok(assignee));
            }
        }));
    }

    #[test]
    fn an_interrupt_stops_the_assignees_step_and_keeps_its_lease() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;

            fixture
                .requester
                .guide_commission(id, GUIDANCE, true)
                .await
                .unwrap();
            pending(&fixture.assignee).await;

            assert!(
                fixture.assignee.take_interrupt(true) && !fixture.assignee.take_interrupt(true),
                "{KEPT_LEASE}"
            );
            assert!(!fixture.assignee.take_stop(), "{KEPT_LEASE}");
            assert_eq!(fixture.assignee.held_commission(), Some(id), "{KEPT_LEASE}");
            let notices = fixture.assignee.take_work_notices();
            assert!(
                notices
                    .iter()
                    .any(|notice| !notice.stop && notice.text == INTERRUPTED_BY_GUIDANCE),
                "{notices:?}"
            );
        }));
    }

    #[test]
    fn interrupts_cool_down_and_wait_unread_one_at_a_time_but_the_owner_skips_the_count() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.hub.set_paused(true).unwrap();
            let requester_interrupts = || fixture.requester.guide_commission(id, GUIDANCE, true);

            assert!(requester_interrupts().await.unwrap().note.interrupt);
            assert_eq!(requester_interrupts().await.unwrap_err(), INTERRUPT_COOLING);
            assert_eq!(
                fixture.owner_guides(id, true).await,
                Err(OwnerRefusal::WrongState(INTERRUPT_COOLING.into()))
            );
            fixture.advance_holding(INTERRUPT_COOLDOWN_MS).await;
            assert_eq!(requester_interrupts().await.unwrap_err(), INTERRUPT_UNREAD);
            assert_eq!(fixture.owner_guides(id, true).await, Ok(true));
            assert_eq!(queued_guidance(&fixture, id).len(), 2);
        }));
    }

    #[test]
    fn owner_guidance_reaches_the_assignee_as_the_owners() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.accepted().await;

            assert_eq!(fixture.owner_guides(id, true).await, Ok(false));

            let guidance = next_message(&fixture.assignee).await;
            let event = guidance.peer_event.unwrap();
            assert_eq!(
                (event.sender_name.as_str(), event.sender_machine.as_deref()),
                (OWNER_SENDER, Some(HUB_NODE))
            );
            assert_eq!(
                event.commission.unwrap().guidance.as_deref(),
                Some(GuidanceFrom::Owner.as_str())
            );
            let notes = fixture.hub.commission(id).await.unwrap().notes;
            assert_eq!(
                notes
                    .iter()
                    .map(|note| (note.author, note.interrupt))
                    .collect::<Vec<_>>(),
                [(None, false)]
            );
        }));
    }

    #[test]
    fn guidance_unread_when_the_commission_finishes_is_taken_back_and_counted_in_the_outcome() {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            let id = fixture.running(None).await;
            fixture.hub.set_paused(true).unwrap();
            for _ in 0..MAX_GUIDANCE_PER_MINUTE {
                fixture
                    .requester
                    .guide_commission(id, GUIDANCE, false)
                    .await
                    .unwrap();
            }

            fixture
                .assignee
                .complete_commission(id, RESULT, Vec::new())
                .await
                .unwrap();

            assert!(queued_guidance(&fixture, id).is_empty(), "{TAKEN_BACK}");
            if let Some(drain) = fixture.hub.set_paused(false).unwrap() {
                smol::spawn(drain).detach();
            }
            let outcome = next_message(&fixture.requester).await;
            let unread = format!("{UNREAD_GUIDANCE_LABEL}{MAX_GUIDANCE_PER_MINUTE}");
            assert!(
                outcome
                    .display_text
                    .as_deref()
                    .is_some_and(|text| text.contains(&unread)),
                "{outcome:?}"
            );
        }));
    }

    #[test_case(false; "by_its_requester")]
    #[test_case(true; "by_the_owner")]
    fn a_request_unread_when_its_commission_is_cancelled_is_taken_back(by_owner: bool) {
        smol::block_on(Box::pin(async {
            let fixture = Fixture::new().await;
            fixture.hub.set_paused(true).unwrap();
            let requested = fixture.request(TEXT, None).await.unwrap().commission;
            let assignee = fixture.agent(ASSIGNEE);
            let waiting = || {
                let mut state = lock(&fixture.hub.0.state);
                state.store.queued(&assignee).unwrap().len()
            };
            assert_eq!(waiting(), 1);

            if by_owner {
                let cancelling =
                    (fixture.hub).cancel_commission(requested.id, requested.revision, REASON);
                cancelling.await.unwrap();
            } else {
                let cancelling = fixture.requester.cancel_commission(requested.id, REASON);
                cancelling.await.unwrap();
            }

            assert_eq!(waiting(), 0, "{TAKEN_BACK}");
        }));
    }

    #[test]
    fn guidance_stays_at_the_requests_hop() {
        smol::block_on(Box::pin(async {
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
                        hop: DEFAULT_MAX_HOPS - 1,
                    },
                    created_ms: now,
                })
                .unwrap();
            lock(&fixture.requester.0.state).cause = Some(MessageKey {
                sender_route,
                message_id: CAUSE.into(),
            });
            let id = fixture.running(None).await;
            let stamp = fixture
                .hub
                .commission(id)
                .await
                .unwrap()
                .commission
                .chain
                .unwrap();
            assert_eq!(stamp.hop, DEFAULT_MAX_HOPS);

            for round in 0..MAX_GUIDANCE_PER_MINUTE {
                let guided = fixture
                    .requester
                    .guide_commission(id, &round.to_string(), false)
                    .await
                    .unwrap();
                next_message(&fixture.assignee).await;
                let assignee = LinkRecipient::Agent(fixture.agent(ASSIGNEE));
                let linked = lock(&fixture.hub.0.state)
                    .store
                    .linked(
                        &assignee,
                        &commission_route(&id).target(),
                        &guided.note.message_id,
                    )
                    .unwrap()
                    .unwrap();
                assert_eq!(linked.stamp, stamp);
            }
        }));
    }
}
