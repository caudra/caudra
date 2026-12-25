//! What a receiving host owes its hub for the mail the hub queued: the
//! journal that recognises a redelivery once a conversation took the message
//! in, the envelopes admitted and not yet taken, which outlive a restart, and
//! the settlements the hub keeps the payload for until it acknowledges them.
//!
//! The hub never offers an admitted row to the same live owner again, so a
//! settlement owed is never given up while its agent lives here: it is
//! journaled with the answer that owes it, retried with backoff, and sent
//! again from the journal on every link and every registration of its agent.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_io::Timer;
use caudra_providers::PeerDeliveryIdentity;
use caudra_storage::StateDir;
use caudra_storage::id::AgentId;
use caudra_storage::mail_journal::{
    HeldEnvelope, JournalEntry, JournalRecord, JournalStatus, MailJournal, OwedSettlement,
};
use caudra_storage::sessions::SessionError;
use event_listener::Event;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::mail::{MailLink, MailSettlement, SettlementOutcome, SettlementToken};
use super::screening::MailVerdict;

use super::{Delivery, lock, wall_ms};

/// Settlements sent from memory. Past it a new one waits in the journal for
/// the next link or registration of its agent.
const MAX_PENDING_SETTLEMENTS: usize = 1_024;
const FIRST_SETTLE_RETRY: Duration = Duration::from_secs(1);
const MAX_SETTLE_RETRY: Duration = Duration::from_secs(60);
pub(super) const JOURNAL_UNAVAILABLE: &str = "The receiver's delivery journal is unavailable";
const NO_JOURNAL: &str = "This host keeps no delivery journal";

/// A queued envelope this host admitted, as it admits it again after a restart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct AdmittedMail {
    pub(super) delivery: Delivery,
    pub(super) settlement: MailSettlement,
    pub(super) queued_until_ms: Option<u64>,
}

struct Pending {
    token: SettlementToken,
    outcome: SettlementOutcome,
}

/// This host's delivery journal, opened on first use.
pub(super) struct Journal {
    /// Where it lives; none for a host that takes no hub mail.
    state: Option<StateDir>,
    open: Mutex<Option<MailJournal>>,
}

impl Journal {
    pub(super) fn new(state: Option<StateDir>) -> Arc<Self> {
        Arc::new(Self {
            state,
            open: Mutex::default(),
        })
    }

    pub(super) fn keeps(&self) -> bool {
        self.state.is_some()
    }

    /// Runs `operation` on the journal, opening it first if needed. Blocks on
    /// the database.
    pub(super) fn run<T>(
        &self,
        operation: impl FnOnce(&mut MailJournal) -> Result<T, SessionError>,
    ) -> Result<T, String> {
        let state = self.state.as_ref().ok_or(NO_JOURNAL)?;
        let mut journal = lock(&self.open);
        if journal.is_none() {
            *journal = Some(MailJournal::open(state).map_err(|error| error.to_string())?);
        }
        operation(journal.as_mut().expect("journal opened")).map_err(|error| error.to_string())
    }
}

pub(super) struct Settlements {
    journal: Arc<Journal>,
    pending: Mutex<VecDeque<Pending>>,
    /// The agents registered here, whose journaled settlements a new link
    /// sends again.
    agents: Mutex<HashSet<AgentId>>,
    /// Verdicts found before their mail was kept, which keeping it records.
    verdicts: Mutex<HashMap<KeptKey, String>>,
    /// Notified when what is owed changes.
    pub(super) changed: Event,
    first_retry: Duration,
}

/// The kept mail one settlement names: its agent, sender and message id.
#[derive(Clone, PartialEq, Eq, Hash)]
struct KeptKey(AgentId, String, String);

impl KeptKey {
    fn of(settlement: &MailSettlement) -> Self {
        Self(
            settlement.token.agent,
            settlement.sender_route.clone(),
            settlement.message_id.clone(),
        )
    }
}

impl Settlements {
    pub(super) fn new(journal: Arc<Journal>) -> Arc<Self> {
        Self::retrying(journal, FIRST_SETTLE_RETRY)
    }

    fn retrying(journal: Arc<Journal>, first_retry: Duration) -> Arc<Self> {
        Arc::new(Self {
            journal,
            pending: Mutex::default(),
            agents: Mutex::default(),
            verdicts: Mutex::default(),
            changed: Event::new(),
            first_retry,
        })
    }

    pub(super) fn lookup(
        &self,
        settlement: &MailSettlement,
    ) -> Result<Option<JournalRecord>, String> {
        self.journal.run(|journal| {
            journal.lookup(
                &settlement.token.agent,
                &settlement.sender_route,
                &settlement.message_id,
            )
        })
    }

    /// Owes the hub `outcome` for `token`, which a committed journal entry
    /// already keeps, until a link acknowledges it.
    pub(super) fn owe(&self, token: SettlementToken, outcome: SettlementOutcome) {
        let mut pending = lock(&self.pending);
        if pending.iter().any(|pending| pending.token == token) {
            return;
        }
        if pending.len() >= MAX_PENDING_SETTLEMENTS {
            return warn!(
                row = token.row,
                agent = %token.agent,
                "settlements full; the journal sends this one on the next link"
            );
        }
        pending.push_back(Pending { token, outcome });
        drop(pending);
        self.changed.notify(usize::MAX);
    }

    pub(super) fn owed(&self, agent: AgentId) -> usize {
        lock(&self.pending)
            .iter()
            .filter(|pending| pending.token.agent == agent)
            .count()
    }

    /// Journals `outcome` for `settlement` off the caller's thread, then owes
    /// the hub it.
    pub(super) fn journal_then_owe(
        self: &Arc<Self>,
        settlement: &MailSettlement,
        outcome: SettlementOutcome,
    ) {
        let entry = journal_entry(settlement, &outcome, wall_ms());
        let token = settlement.token.clone();
        let settlements = Arc::clone(self);
        smol::spawn(async move {
            let journaling = Arc::clone(&settlements);
            let recorded = smol::unblock(move || {
                journaling
                    .journal
                    .run(|journal| journal.record(&entry))
            })
            .await;
            match recorded {
                Ok(_) => settlements.owe(token, outcome),
                Err(error) => {
                    warn!(%error, row = token.row, "settlement not journaled; the hub delivers it again");
                }
            }
        })
        .detach();
    }

    /// Lists `agent` as registered here, so each new link sends again what
    /// its journal owes.
    pub(super) fn adopt(&self, agent: AgentId) {
        lock(&self.agents).insert(agent);
    }

    /// Stops sending what `agent` owes from memory once its session closed;
    /// the journal keeps it for its next registration.
    pub(super) fn release(&self, agent: AgentId) {
        lock(&self.agents).remove(&agent);
        lock(&self.pending).retain(|pending| pending.token.agent != agent);
        self.changed.notify(usize::MAX);
    }

    /// Owes again what the journal says `agents` owe.
    pub(super) async fn replay(self: &Arc<Self>, agents: impl IntoIterator<Item = AgentId>) {
        for agent in agents {
            let settlements = Arc::clone(self);
            let owed =
                smol::unblock(move || settlements.journal.run(|journal| journal.owed(&agent)))
                    .await;
            let owed = match owed {
                Ok(owed) => owed,
                Err(error) => {
                    warn!(%error, %agent, "owed settlements unreadable");
                    continue;
                }
            };
            for OwedSettlement {
                row,
                nonce,
                outcome,
            } in owed
            {
                match serde_json::from_str(&outcome) {
                    Ok(outcome) => self.owe(SettlementToken { row, agent, nonce }, outcome),
                    Err(error) => warn!(%error, row, %agent, "owed settlement unreadable"),
                }
            }
        }
    }

    /// Keeps `admitted` for `identity` off the caller's thread, with what
    /// content screening found in it once known, so a restart admits it
    /// again without screening it again.
    pub(super) fn keep(self: &Arc<Self>, admitted: &AdmittedMail, verdict: Option<&MailVerdict>) {
        let envelope = match serde_json::to_string(admitted) {
            Ok(envelope) => envelope,
            Err(error) => return warn!(%error, "admitted mail not kept"),
        };
        let settlement = &admitted.settlement;
        let held = HeldEnvelope {
            identity: settlement.token.agent,
            sender_route: settlement.sender_route.clone(),
            message_id: settlement.message_id.clone(),
            digest: settlement.digest,
            envelope,
            held_ms: wall_ms(),
            verdict: verdict.and_then(stored_verdict),
        };
        let key = KeptKey::of(settlement);
        let settlements = Arc::clone(self);
        smol::spawn(async move {
            let keeping = Arc::clone(&settlements);
            let kept = smol::unblock(move || {
                keeping.journal.run(|journal| {
                    let verdict = lock(&keeping.verdicts).remove(&key);
                    journal.hold(&held)?;
                    if let Some(verdict) = verdict {
                        journal.screened(&key.0, &key.1, &key.2, &verdict)?;
                    }
                    Ok(())
                })
            })
            .await;
            if let Err(error) = kept {
                warn!(%error, "admitted mail not kept; the hub delivers it again");
            }
            settlements.changed.notify(usize::MAX);
        })
        .detach();
    }

    /// Records `verdict` for the kept mail `settlement` names, off the
    /// caller's thread. One that lands before the mail is kept waits for
    /// [`Self::keep`] to record it.
    pub(super) fn screened(self: &Arc<Self>, settlement: &MailSettlement, verdict: &MailVerdict) {
        let Some(verdict) = stored_verdict(verdict) else {
            return;
        };
        let key = KeptKey::of(settlement);
        lock(&self.verdicts).insert(key.clone(), verdict.clone());
        let settlements = Arc::clone(self);
        smol::spawn(async move {
            let keeping = Arc::clone(&settlements);
            let recorded = smol::unblock(move || {
                keeping.journal.run(|journal| {
                    if journal.screened(&key.0, &key.1, &key.2, &verdict)? {
                        lock(&keeping.verdicts).remove(&key);
                    }
                    Ok(())
                })
            })
            .await;
            if let Err(error) = recorded {
                warn!(%error, "screening verdict not kept; a restart screens the mail again");
            }
            settlements.changed.notify(usize::MAX);
        })
        .detach();
    }

    /// The mail `identity` admitted and no conversation took yet, oldest
    /// first, with what content screening found in it when it finished.
    pub(super) async fn kept(
        self: &Arc<Self>,
        identity: AgentId,
    ) -> Result<Vec<(AdmittedMail, Option<MailVerdict>)>, String> {
        let settlements = Arc::clone(self);
        let held =
            smol::unblock(move || settlements.journal.run(|journal| journal.held(&identity)))
                .await?;
        Ok(held
            .into_iter()
            .filter_map(|held| {
                let admitted = serde_json::from_str(&held.envelope)
                    .inspect_err(
                        |error| warn!(%error, message = held.message_id, "kept mail unreadable"),
                    )
                    .ok()?;
                let verdict = held.verdict.and_then(|verdict| {
                    serde_json::from_str(&verdict)
                        .inspect_err(|error| warn!(%error, "kept screening verdict unreadable"))
                        .ok()
                });
                Some((admitted, verdict))
            })
            .collect())
    }

    /// Takes `token` off what is owed, in the journal first, once the hub
    /// acknowledged it.
    async fn acknowledged(self: &Arc<Self>, token: SettlementToken) {
        let settlements = Arc::clone(self);
        let (agent, row) = (token.agent, token.row);
        let forgotten = smol::unblock(move || {
            settlements
                .journal
                .run(|journal| journal.acknowledged(&agent, row))
        })
        .await;
        if let Err(error) = forgotten {
            warn!(%error, row, %agent, "acknowledged settlement stays journaled");
        }
        lock(&self.pending).retain(|pending| pending.token != token);
        self.changed.notify(usize::MAX);
    }

    /// Puts `token` behind the rest after a failed try, so one the hub keeps
    /// refusing never stalls the others.
    fn failed(&self, token: &SettlementToken) {
        let mut pending = lock(&self.pending);
        if let Some(index) = pending.iter().position(|pending| pending.token == *token)
            && let Some(failed) = pending.remove(index)
        {
            pending.push_back(failed);
        }
    }
}

/// Sends what `settlements` owes through `link` until the host replaces the
/// link, first sending again what its agents' journal still owes. Waits while
/// nothing is owed, and backs off while the hub refuses.
pub(super) async fn settle_through(settlements: Arc<Settlements>, link: Arc<dyn MailLink>) {
    let agents: Vec<AgentId> = lock(&settlements.agents).iter().copied().collect();
    settlements.replay(agents).await;
    let mut retry = settlements.first_retry;
    loop {
        let changed = settlements.changed.listen();
        let next = lock(&settlements.pending)
            .front()
            .map(|pending| (pending.token.clone(), pending.outcome.clone()));
        let Some((token, outcome)) = next else {
            changed.await;
            continue;
        };
        match link.settle(token.clone(), outcome).await {
            Ok(()) => {
                settlements.acknowledged(token).await;
                retry = settlements.first_retry;
            }
            Err(error) => {
                warn!(%error, row = token.row, agent = %token.agent, ?retry, "settlement failed; retrying");
                settlements.failed(&token);
                Timer::after(retry).await;
                retry = (retry * 2).min(MAX_SETTLE_RETRY);
            }
        }
    }
}

fn stored_verdict(verdict: &MailVerdict) -> Option<String> {
    serde_json::to_string(verdict)
        .inspect_err(|error| warn!(%error, "screening verdict not kept"))
        .ok()
}

/// The journal record of `settlement` once its observation is committed.
pub(super) fn delivered(settlement: &MailSettlement, now_ms: u64) -> JournalEntry {
    journal_entry(settlement, &SettlementOutcome::Settled, now_ms)
}

/// The journal record of `outcome` for `settlement`, owing the hub it.
pub(super) fn journal_entry(
    settlement: &MailSettlement,
    outcome: &SettlementOutcome,
    now_ms: u64,
) -> JournalEntry {
    let status = match outcome {
        SettlementOutcome::Settled => JournalStatus::Delivered,
        SettlementOutcome::Rejected { .. } => JournalStatus::Refused,
    };
    JournalEntry {
        identity: settlement.token.agent,
        sender_route: settlement.sender_route.clone(),
        message_id: settlement.message_id.clone(),
        digest: settlement.digest,
        status,
        now_ms,
        owed: serde_json::to_string(outcome)
            .inspect_err(|error| warn!(%error, "settlement outcome not journaled"))
            .ok()
            .map(|outcome| OwedSettlement {
                row: settlement.token.row,
                nonce: settlement.token.nonce.clone(),
                outcome,
            }),
    }
}

pub(super) fn delivery_identity(settlement: &MailSettlement) -> Box<PeerDeliveryIdentity> {
    let mut digest = String::with_capacity(settlement.digest.len() * 2);
    for byte in settlement.digest {
        let _ = write!(digest, "{byte:02x}");
    }
    Box::new(PeerDeliveryIdentity {
        agent: settlement.token.agent.to_string(),
        sender_route: settlement.sender_route.clone(),
        digest,
    })
}

#[cfg(all(test, unix))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use caudra_storage::StateDir;
    use caudra_storage::id::{AgentId, SessionId, SpaceId};
    use caudra_storage::mail_journal::DIGEST_BYTES;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{Journal, Settlements, delivered, settle_through};
    use crate::peers::mail::{
        Answered, Directory, MailFuture, MailLink, MailSettlement, SettlementOutcome,
        SettlementToken,
    };
    use crate::peers::{Delivery, PeerInfo, STATUS_QUEUED, SendReceipt, SenderNode, lock, wall_ms};

    const NODE: &str = "node";
    const SENDER_ROUTE: &str = "sender-route";
    const MESSAGE_ID: &str = "pmsg_brisk-calm-otter";
    const NONCE: &str = "settlement-nonce";
    const QUEUE_ROW: i64 = 3;
    const HUB_REFUSED: &str = "hub refused the settlement";

    /// A hub that refuses the first `failures` settlements, then takes them.
    struct FlakyHub {
        node: SenderNode,
        failures: AtomicUsize,
        attempts: AtomicUsize,
        settled: Mutex<Vec<SettlementToken>>,
    }

    impl FlakyHub {
        fn new(failures: usize) -> Arc<Self> {
            Arc::new(Self {
                node: SenderNode {
                    id: NODE.into(),
                    label: NODE.into(),
                },
                failures: AtomicUsize::new(failures),
                attempts: AtomicUsize::new(0),
                settled: Mutex::default(),
            })
        }
    }

    impl MailLink for FlakyHub {
        fn node(&self) -> &SenderNode {
            &self.node
        }

        fn directory(
            &self,
            _session: SessionId,
            _space: SpaceId,
        ) -> MailFuture<'_, Result<Directory, String>> {
            Box::pin(async { Ok(Directory::default()) })
        }

        fn send(
            &self,
            _target: String,
            delivery: Delivery,
            _key: Option<String>,
        ) -> MailFuture<'_, Answered<SendReceipt>> {
            Box::pin(async move {
                Answered::fresh(SendReceipt::new(STATUS_QUEUED, &delivery.message_id, None))
            })
        }

        fn roster(&self, _peers: Vec<PeerInfo>) -> MailFuture<'_, ()> {
            Box::pin(async {})
        }

        fn claim(
            &self,
            _session: SessionId,
            _handle: String,
            _space: SpaceId,
        ) -> MailFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn settle(
            &self,
            token: SettlementToken,
            _outcome: SettlementOutcome,
        ) -> MailFuture<'_, Result<(), String>> {
            self.attempts.fetch_add(1, Ordering::AcqRel);
            let refused = self
                .failures
                .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                    left.checked_sub(1)
                })
                .is_ok();
            if !refused {
                lock(&self.settled).push(token);
            }
            Box::pin(async move {
                if refused {
                    Err(HUB_REFUSED.into())
                } else {
                    Ok(())
                }
            })
        }
    }

    fn settlement(agent: AgentId) -> MailSettlement {
        MailSettlement {
            token: SettlementToken {
                row: QUEUE_ROW,
                agent,
                nonce: NONCE.into(),
            },
            sender_route: SENDER_ROUTE.into(),
            message_id: MESSAGE_ID.into(),
            digest: [1; DIGEST_BYTES],
        }
    }

    fn state() -> (TempDir, StateDir) {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_owned());
        (directory, state)
    }

    /// Settlements over `state` that retry at once, owing what `agent`'s
    /// committed save journaled when `owing`.
    fn journaled(state: &StateDir, agent: AgentId, owing: bool) -> Arc<Settlements> {
        let settlements = Settlements::retrying(Journal::new(Some(state.clone())), Duration::ZERO);
        let entry = delivered(&settlement(agent), wall_ms());
        settlements
            .journal
            .run(|journal| journal.record(&entry))
            .unwrap();
        if owing {
            settlements.owe(settlement(agent).token, SettlementOutcome::Settled);
        }
        settlements
    }

    /// Waits until `hub` took one settlement and nothing stays owed.
    async fn acknowledged(settlements: &Settlements, hub: &FlakyHub, agent: AgentId) {
        loop {
            let changed = settlements.changed.listen();
            if !lock(&hub.settled).is_empty() && settlements.owed(agent) == 0 {
                return;
            }
            changed.await;
        }
    }

    fn journal_owes(settlements: &Settlements, agent: AgentId) -> usize {
        settlements
            .journal
            .run(|journal| journal.owed(&agent))
            .unwrap()
            .len()
    }

    #[test_case(0; "first_try")]
    #[test_case(25; "after_many_refusals")]
    fn an_owed_settlement_is_retried_on_the_same_link_until_acknowledged(failures: usize) {
        smol::block_on(async {
            let (_directory, state) = state();
            let agent = AgentId::generate();
            let settlements = journaled(&state, agent, true);
            let hub = FlakyHub::new(failures);
            let _settling = smol::spawn(settle_through(
                Arc::clone(&settlements),
                Arc::clone(&hub) as Arc<dyn MailLink>,
            ));
            acknowledged(&settlements, &hub, agent).await;
            assert_eq!(hub.attempts.load(Ordering::Acquire), failures + 1);
            assert_eq!(*lock(&hub.settled), [settlement(agent).token]);
            assert_eq!(journal_owes(&settlements, agent), 0);
        });
    }

    #[test]
    fn a_restarted_receiver_sends_what_its_journal_owes_on_the_next_link() {
        smol::block_on(async {
            let (_directory, state) = state();
            let agent = AgentId::generate();
            drop(journaled(&state, agent, false));
            let restarted =
                Settlements::retrying(Journal::new(Some(state.clone())), Duration::ZERO);
            restarted.adopt(agent);
            let hub = FlakyHub::new(1);
            let _settling = smol::spawn(settle_through(
                Arc::clone(&restarted),
                Arc::clone(&hub) as Arc<dyn MailLink>,
            ));
            acknowledged(&restarted, &hub, agent).await;
            assert_eq!(*lock(&hub.settled), [settlement(agent).token]);
            assert_eq!(journal_owes(&restarted, agent), 0);
        });
    }
}
