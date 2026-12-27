//! Retry keys at the hub. A keyed request belongs to the principal the hub
//! attests, never to anything the caller says. Its first attempt freezes
//! what it resolved before anything goes out and settles the outcome once
//! it is known, and a repeat answers from those instead of sending again.

use caudra_providers::PeerAudience;
use caudra_storage::chains::ChainStamp;
use caudra_storage::mail_ingress::token_principal;
pub(super) use caudra_storage::messages::SESSION_PRINCIPAL;
use caudra_storage::messages::{
    Attempt, Freeze, MessageLog, MessageLogError, NewMessage, OWNER_SESSION, PENDING,
    PRINCIPAL_NODE_SEPARATOR, QueuedWork, RequestEnvelope, RequestError, RequestKey,
    RequestNamespace, Reserved, SCRIPT_PRINCIPAL, STALE_ATTEMPT_MS, check_request_key,
};
pub use caudra_storage::messages::{INVALID_REQUEST_KEY, MAX_REQUEST_KEY_BYTES};
use caudra_storage::spaces::GENERAL;
use serde::{Deserialize, Serialize};

use super::super::{
    Delivery, PeerInfo, PublishReceipt, RETRY_WINDOW, STATUS_REFUSED, STATUS_UNAVAILABLE,
    STATUS_UNKNOWN, SendReceipt, digest, retry_destination,
};
use super::command::ExternalSender;
use super::ledger::{Destination, Outcome};
use super::{FORWARD_TIMEOUT, MailStore, RouterState};

pub const REQUEST_CONFLICT: &str = "This retry key was already used for a different request";
pub const REQUEST_IN_FLIGHT: &str =
    "The first request under this retry key is still running; try again shortly";
pub const REQUESTS_FULL: &str = "The messaging hub holds too many retry keys to take a new one";
pub const SENDER_REQUESTS_FULL: &str =
    "This sender holds too many retry keys to take a new one until older ones expire";
pub const REQUEST_UNREADABLE: &str =
    "The messaging hub could not read what the first request under this retry key recorded";
const REQUEST_UNDIGESTED: &str = "The messaging hub could not digest this request";
pub(super) const AGENT_PRINCIPAL: &str = "agent:";
const HOOK_PRINCIPAL: &str = "/hook:";
const REQUEST_FIELD: &str = "mail_requests record";
const RETRY_WINDOW_MS: u64 = RETRY_WINDOW.as_millis() as u64;
const _: () = assert!(STALE_ATTEMPT_MS >= 2 * FORWARD_TIMEOUT.as_millis() as u64);

/// What a keyed request asks for.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Operation {
    Send,
    Publish,
    Broadcast,
}

impl Operation {
    pub(super) fn of(audience: &PeerAudience) -> Self {
        match audience {
            PeerAudience::Direct => Self::Send,
            PeerAudience::Topic { .. } => Self::Publish,
            PeerAudience::Broadcast => Self::Broadcast,
        }
    }
}

/// What two attempts must share to be one request: never when they were
/// made, the route generation, or who listens now.
#[derive(Serialize)]
struct Fingerprint<'a> {
    operation: Operation,
    destination: String,
    text: &'a str,
    reply_to: Option<&'a str>,
    reply_sender: Option<&'a str>,
    thread: bool,
    hook: Option<&'a str>,
    /// The label a sender outside every session sends under.
    label: Option<&'a str>,
}

/// A request under a retry key, as the hub attests and compares it.
#[derive(Debug, Clone)]
pub(super) struct KeyedRequest {
    pub(super) key: RequestKey,
    digest: [u8; 32],
}

impl KeyedRequest {
    /// `destination` is the target or topic as the caller wrote it, empty
    /// for a broadcast; a route counts without its generation.
    pub(super) fn new(
        principal: String,
        key: String,
        destination: &str,
        delivery: &Delivery,
    ) -> Result<Self, KeyRefusal> {
        check_request_key(&key).map_err(|_| KeyRefusal::Invalid)?;
        let digest = digest(&Fingerprint {
            operation: Operation::of(&delivery.audience),
            destination: retry_destination(destination),
            text: &delivery.text,
            reply_to: delivery.reply_to.as_deref(),
            reply_sender: delivery.reply_sender.as_deref(),
            thread: !delivery.audience.is_direct() && delivery.reply_to.is_some(),
            hook: delivery.sender.hook.as_deref(),
            label: delivery
                .sender
                .external
                .then_some(delivery.sender.name.as_str()),
        })
        .map_err(|_| KeyRefusal::Undigested)?;
        // A hook names no key of its own: the session derives it
        // from the firing.
        let namespace = match delivery.sender.hook {
            Some(_) => RequestNamespace::Automatic,
            None => RequestNamespace::Caller,
        };
        Ok(Self {
            key: RequestKey {
                principal,
                namespace,
                key,
            },
            digest,
        })
    }
}

/// Why a keyed request was refused before it did anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyRefusal {
    Invalid,
    Conflict,
    InFlight,
    Full,
    SenderFull,
    Unreadable,
    Undigested,
}

impl KeyRefusal {
    pub(super) fn reason(self) -> &'static str {
        match self {
            Self::Invalid => INVALID_REQUEST_KEY,
            Self::Conflict => REQUEST_CONFLICT,
            Self::InFlight => REQUEST_IN_FLIGHT,
            Self::Full => REQUESTS_FULL,
            Self::SenderFull => SENDER_REQUESTS_FULL,
            Self::Unreadable => REQUEST_UNREADABLE,
            Self::Undigested => REQUEST_UNDIGESTED,
        }
    }

    /// The receipt status a send refused this way answers.
    pub(super) fn status(self) -> &'static str {
        match self {
            Self::Invalid | Self::Conflict => STATUS_REFUSED,
            Self::InFlight
            | Self::Full
            | Self::SenderFull
            | Self::Unreadable
            | Self::Undigested => STATUS_UNAVAILABLE,
        }
    }
}

/// What the first attempt resolved before it sent anything.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Plan {
    pub(super) issued_ms: u64,
    pub(super) stamp: ChainStamp,
    /// The message as the hub attested and sent it, which a resend repeats
    /// exactly, so its recipients know it for the same one.
    pub(super) delivery: Delivery,
    pub(super) destinations: Vec<Destination>,
    pub(super) skipped: usize,
    /// The session the history keys the copy for a thread root's author by.
    pub(super) author: Option<String>,
}

/// What became of a keyed request, in its plan's order, as the hub run
/// `run` last learned it. `None` when the attempt died before it settled,
/// so no run alive knows what its sends became.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Settled {
    pub(super) run: Option<String>,
    pub(super) outcomes: Vec<Outcome>,
    pub(super) queued: Vec<QueuedWork>,
}

impl Settled {
    /// These outcomes, each still unknown taking what `later` learned, so a
    /// late or overlapping attempt never undoes a known one.
    pub(super) fn merged(mut self, later: Self) -> Self {
        for (outcome, learned) in self.outcomes.iter_mut().zip(later.outcomes) {
            if outcome.0 == STATUS_UNKNOWN {
                *outcome = learned;
            }
        }
        Self {
            run: later.run,
            ..self
        }
    }
}

/// A repeat of a request whose first attempt froze its plan.
#[derive(Debug, Clone)]
pub(super) struct Earlier {
    pub(super) plan: Plan,
    pub(super) settled: Settled,
    /// Whether this repeat sends again to the recipients whose outcome is
    /// unknown: only within the delivery window of the run that sent it,
    /// and only one repeat at a time.
    pub(super) resend: bool,
}

impl Earlier {
    /// The outcomes that stand, `None` where the repeat sends again.
    pub(super) fn standing(&self) -> Vec<Option<Outcome>> {
        self.settled
            .outcomes
            .iter()
            .map(|outcome| (!(self.resend && outcome.0 == STATUS_UNKNOWN)).then(|| outcome.clone()))
            .collect()
    }

    pub(super) fn send_receipt(&self) -> SendReceipt {
        send_receipt(&self.plan.delivery.message_id, &self.settled.outcomes)
    }

    pub(super) fn publish_receipt(&self) -> PublishReceipt {
        publish_receipt(&self.plan, &self.settled)
    }

    /// The route the first attempt sent from, which a replay names.
    pub(super) fn sender_route(&self) -> String {
        self.plan.delivery.sender.route.target()
    }
}

/// What reserving a key lets the attempt do.
#[derive(Debug)]
pub(super) enum Admitted {
    /// Run it: the key is new, or an earlier run abandoned it before it
    /// froze anything.
    Fresh,
    Earlier(Box<Earlier>),
}

/// Reserves `request`'s key for hub run `run`. An attempt a dead run left
/// unsettled settles here from the history, sending nothing.
pub(super) fn reserve(
    log: &mut MessageLog,
    request: &KeyedRequest,
    run: &str,
    now_ms: u64,
) -> Result<Result<Admitted, KeyRefusal>, MessageLogError> {
    let attempt = Attempt { run, now_ms };
    let reserved = match log
        .requests()
        .reserve(&request.key, &request.digest, &attempt)
    {
        Ok(reserved) => reserved,
        Err(RequestError::Full) => return Ok(Err(KeyRefusal::Full)),
        Err(RequestError::SenderFull) => return Ok(Err(KeyRefusal::SenderFull)),
        Err(error) => return Err(error.into()),
    };
    let (envelope, settled) = match reserved {
        Reserved::Fresh | Reserved::Abandoned { envelope: None } => return Ok(Ok(Admitted::Fresh)),
        Reserved::Conflict => return Ok(Err(KeyRefusal::Conflict)),
        Reserved::InFlight => return Ok(Err(KeyRefusal::InFlight)),
        Reserved::Replay { envelope: None, .. } => return Ok(Err(KeyRefusal::Unreadable)),
        Reserved::Replay {
            result,
            envelope: Some(envelope),
        } => (envelope, Some(result)),
        Reserved::Abandoned {
            envelope: Some(envelope),
        } => (envelope, None),
    };
    let Ok(plan) = serde_json::from_str::<Plan>(&envelope.body) else {
        return Ok(Err(KeyRefusal::Unreadable));
    };
    let settled = match settled {
        Some(result) => match serde_json::from_str::<Settled>(&result) {
            Ok(settled) => settled,
            Err(_) => return Ok(Err(KeyRefusal::Unreadable)),
        },
        None => {
            let settled = recovered(log, &envelope, &plan)?;
            settle(log, request, settled.clone())?;
            settled
        }
    };
    // A replay of an owner confirmation reads its receipt only. Never use
    // an old approval to trigger new delivery after the audience changed.
    let resend = request.key.principal != OWNER_SESSION
        && settled.run.as_deref() == Some(run)
        && now_ms < plan.issued_ms.saturating_add(RETRY_WINDOW_MS)
        && settled
            .outcomes
            .iter()
            .any(|outcome| outcome.0 == STATUS_UNKNOWN)
        && log.requests().claim_resend(&request.key, &attempt)?;
    Ok(Ok(Admitted::Earlier(Box::new(Earlier {
        plan,
        settled,
        resend,
    }))))
}

/// What the history says became of an abandoned attempt's plan: each
/// recipient's recorded outcome, `unknown` where none is final.
fn recovered(
    log: &MessageLog,
    envelope: &RequestEnvelope,
    plan: &Plan,
) -> Result<Settled, MessageLogError> {
    let seq = log.recorded(&envelope.sender_route, &envelope.message_id)?;
    let (deliveries, queued) = match seq {
        Some(seq) => (log.deliveries(&[seq])?, log.queued_work(seq)?),
        None => (Vec::new(), Vec::new()),
    };
    let outcomes = plan
        .destinations
        .iter()
        .map(|destination| {
            deliveries
                .iter()
                .find(|delivery| delivery.recipient_session == destination.session)
                .filter(|delivery| delivery.status != PENDING)
                .map_or_else(
                    || (STATUS_UNKNOWN.to_owned(), None),
                    |delivery| (delivery.status.clone(), delivery.reason.clone()),
                )
        })
        .collect();
    Ok(Settled {
        run: None,
        outcomes,
        queued,
    })
}

/// Runs `record`, the history write `entry` needs before anything goes
/// out, freezing `plan` in the same transaction for the attempt of `run`
/// that holds `request`'s key. A failed write frees the key, since nothing
/// went out; a key another attempt took over meanwhile is left to it.
pub(super) fn record_frozen<T>(
    log: &mut MessageLog,
    request: &KeyedRequest,
    run: &str,
    entry: &NewMessage,
    plan: &Plan,
    record: impl FnOnce(&mut MessageLog, Freeze<'_>) -> Result<T, MessageLogError>,
) -> Result<Result<T, KeyRefusal>, MessageLogError> {
    let envelope = RequestEnvelope {
        sender_route: entry.sender.route.clone(),
        message_id: entry.message_id.clone(),
        body: serde_json::to_string(plan).map_err(stored)?,
    };
    let freeze = Freeze {
        key: &request.key,
        run,
        envelope: &envelope,
    };
    match record(log, freeze) {
        Ok(recorded) => Ok(Ok(recorded)),
        Err(MessageLogError::Request(RequestError::Taken)) => Ok(Err(KeyRefusal::InFlight)),
        Err(error) => {
            abandon(log, request)?;
            Err(error)
        }
    }
}

/// Stores `settled` as what a repeat of `request` answers, keeping each
/// outcome an earlier attempt already knows.
pub(super) fn settle(
    log: &mut MessageLog,
    request: &KeyedRequest,
    settled: Settled,
) -> Result<(), MessageLogError> {
    let earlier = log
        .requests()
        .result(&request.key)?
        .and_then(|result| serde_json::from_str::<Settled>(&result).ok());
    let settled = match earlier {
        Some(earlier) => earlier.merged(settled),
        None => settled,
    };
    let result = serde_json::to_string(&settled).map_err(stored)?;
    log.requests().settle(&request.key, &result)?;
    Ok(())
}

/// Frees `request`'s key once its attempt was refused before it sent
/// anything, so a repeat runs afresh.
pub(super) fn abandon(log: &mut MessageLog, request: &KeyedRequest) -> Result<(), MessageLogError> {
    log.requests().abandon(&request.key)?;
    Ok(())
}

fn stored(_: serde_json::Error) -> MessageLogError {
    MessageLogError::Invalid(REQUEST_FIELD)
}

pub(super) fn send_receipt(message_id: &str, outcomes: &[Outcome]) -> SendReceipt {
    let (status, reason) = outcomes
        .first()
        .cloned()
        .unwrap_or_else(|| (STATUS_UNKNOWN.to_owned(), None));
    SendReceipt::new(&status, message_id, reason.as_deref())
}

pub(super) fn publish_receipt(plan: &Plan, settled: &Settled) -> PublishReceipt {
    PublishReceipt {
        message_id: plan.delivery.message_id.clone(),
        audience: plan.delivery.audience.clone(),
        recipients: plan
            .destinations
            .iter()
            .zip(&settled.outcomes)
            .map(|(destination, (status, reason))| {
                destination.receipt(status.clone(), reason.clone())
            })
            .collect(),
        skipped: plan.skipped,
        queued: settled.queued.clone(),
    }
}

impl<S: MailStore> RouterState<S> {
    /// Whom the keys of `sender`, a session `endpoint` lists, belong to: the
    /// persistent agent it runs as, so its keys outlive the session, else
    /// the session on the machine the transport attested, either one apart
    /// for each hook the sender names, which scopes its own keys only.
    pub(super) fn key_principal(
        &mut self,
        endpoint: u64,
        sender: &PeerInfo,
        hook: Option<&str>,
    ) -> Result<String, String> {
        let mut agent = None;
        if let Some(alias) = self.held_alias(endpoint, sender)
            && let Some(pin) = self.store.pin(&alias)?
            && self
                .store
                .agent(&pin.agent)?
                .is_some_and(|agent| agent.persistent)
        {
            agent = Some(pin.agent);
        }
        let mut principal = match agent {
            Some(agent) => format!("{AGENT_PRINCIPAL}{agent}"),
            None => format!(
                "{SESSION_PRINCIPAL}{}{PRINCIPAL_NODE_SEPARATOR}{}",
                self.endpoints[&endpoint].node.id, sender.session_id
            ),
        };
        if let Some(hook) = hook {
            principal.push_str(HOOK_PRINCIPAL);
            principal.push_str(hook);
        }
        Ok(principal)
    }
}

impl ExternalSender {
    /// Whom the keys of this sender belong to: its ingress token, else the
    /// script's label on the machine the transport attested.
    pub(super) fn key_principal(&self, label: &str) -> String {
        match &self.token {
            Some(token) => token_principal(token),
            None => {
                let script = format!(
                    "{SCRIPT_PRINCIPAL}{}{PRINCIPAL_NODE_SEPARATOR}{label}",
                    self.node.id
                );
                match self.viewer {
                    Some(space) if space != GENERAL => format!("{space}/{script}"),
                    _ => script,
                }
            }
        }
    }
}
