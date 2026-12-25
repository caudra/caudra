//! What a host's sessions spent, owed to the hub until it charges it. The
//! hub charges each turn key once, so a report sent again, on this link or
//! the next, is never charged twice. The journal keeps what is owed until
//! the hub answers it, so a restart reports it on the next link.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_io::Timer;
use caudra_storage::mail_journal::OwedSpend;
use event_listener::Event;
use tracing::warn;

use super::mail::{MailLink, TurnSpend};
use super::settlement::Journal;
use super::{lock, wall_ms};

/// Reports kept in memory. Past it a kept one waits in the journal until
/// the reports before it are answered, and one the journal could not keep
/// goes uncharged.
const MAX_PENDING_SPENDS: usize = 1_024;
const FIRST_REPORT_RETRY: Duration = Duration::from_secs(1);
const MAX_REPORT_RETRY: Duration = Duration::from_secs(60);

pub(super) struct Spends {
    journal: Arc<Journal>,
    pending: Mutex<VecDeque<TurnSpend>>,
    /// Set when the journal keeps a report memory had no room for.
    behind: AtomicBool,
    changed: Event,
    first_retry: Duration,
}

impl Spends {
    pub(super) fn new(journal: Arc<Journal>) -> Arc<Self> {
        Self::retrying(journal, FIRST_REPORT_RETRY)
    }

    fn retrying(journal: Arc<Journal>, first_retry: Duration) -> Arc<Self> {
        Arc::new(Self {
            journal,
            pending: Mutex::default(),
            behind: AtomicBool::new(false),
            changed: Event::new(),
            first_retry,
        })
    }

    /// Keeps `spend`, reported as `node`, in the journal off the caller's
    /// thread, then owes the hub it until a link reports it.
    pub(super) fn owe(self: &Arc<Self>, spend: TurnSpend, node: Option<String>) {
        let spends = Arc::clone(self);
        smol::spawn(async move {
            let keeping = Arc::clone(&spends);
            let kept = smol::unblock(move || {
                let kept = keeping.keep(&spend, node);
                (spend, kept)
            })
            .await;
            spends.queue(kept.0, kept.1);
        })
        .detach();
    }

    /// Whether the journal now keeps `spend`. Blocks on the database.
    fn keep(&self, spend: &TurnSpend, node: Option<String>) -> bool {
        if !self.journal.keeps() {
            return false;
        }
        let owed = match serde_json::to_string(spend) {
            Ok(json) => OwedSpend {
                turn_key: spend.turn_key.clone(),
                node,
                spend: json,
                owed_ms: wall_ms(),
            },
            Err(error) => {
                warn!(%error, turn_key = spend.turn_key, "spend report not kept");
                return false;
            }
        };
        match self.journal.run(|journal| journal.owe_spend(&owed)) {
            Ok(0) => true,
            Ok(dropped) => {
                warn!(dropped, "owed spend reports full; the oldest go uncharged");
                true
            }
            Err(error) => {
                warn!(
                    %error,
                    turn_key = spend.turn_key,
                    "spend report not kept; a restart loses it"
                );
                false
            }
        }
    }

    /// Queues `spend` for the reporter once, unless memory is full.
    fn queue(&self, spend: TurnSpend, kept: bool) {
        let mut pending = lock(&self.pending);
        if pending.iter().any(|owed| owed.turn_key == spend.turn_key) {
            return;
        }
        if pending.len() >= MAX_PENDING_SPENDS {
            if kept {
                self.behind.store(true, Ordering::Release);
            } else {
                warn!(
                    turn_key = spend.turn_key,
                    micros = spend.micros,
                    "spend reports full; this one goes uncharged"
                );
            }
            return;
        }
        pending.push_back(spend);
        drop(pending);
        self.changed.notify(usize::MAX);
    }

    /// Owes again what the journal keeps for `node`.
    async fn replay(self: &Arc<Self>, node: &str) {
        if !self.journal.keeps() {
            return;
        }
        let spends = Arc::clone(self);
        let node = node.to_owned();
        let owed = smol::unblock(move || {
            spends
                .journal
                .run(|journal| journal.owed_spends(&node, wall_ms()))
        })
        .await;
        let owed = match owed {
            Ok(owed) => owed,
            Err(error) => return warn!(%error, "owed spend reports unreadable"),
        };
        for owed in owed {
            match serde_json::from_str(&owed.spend) {
                Ok(spend) => self.queue(spend, true),
                Err(error) => {
                    warn!(%error, turn_key = owed.turn_key, "owed spend report unreadable")
                }
            }
        }
    }

    /// Takes `turn_key` off what is owed, in the journal first, once the hub
    /// answered its report.
    async fn answered(self: &Arc<Self>, turn_key: String) {
        if self.journal.keeps() {
            let spends = Arc::clone(self);
            let key = turn_key.clone();
            let forgotten =
                smol::unblock(move || spends.journal.run(|journal| journal.spend_answered(&key)))
                    .await;
            if let Err(error) = forgotten {
                warn!(%error, turn_key, "answered spend report stays kept");
            }
        }
        lock(&self.pending).retain(|spend| spend.turn_key != turn_key);
        self.changed.notify(usize::MAX);
    }

    /// Puts `turn_key` behind the rest after a failed try.
    fn failed(&self, turn_key: &str) {
        let mut pending = lock(&self.pending);
        if let Some(index) = pending.iter().position(|spend| spend.turn_key == turn_key)
            && let Some(failed) = pending.remove(index)
        {
            pending.push_back(failed);
        }
    }
}

/// Reports what `spends` owes through `link` until the host replaces the
/// link, first owing again what the journal keeps for its node. Waits while
/// nothing is owed, and backs off while the hub refuses.
pub(super) async fn report_through(spends: Arc<Spends>, link: Arc<dyn MailLink>) {
    let node = link.node().id.clone();
    spends.replay(&node).await;
    let mut retry = spends.first_retry;
    loop {
        let changed = spends.changed.listen();
        let next = lock(&spends.pending).front().cloned();
        let Some(spend) = next else {
            if spends.behind.swap(false, Ordering::AcqRel) {
                spends.replay(&node).await;
            } else {
                changed.await;
            }
            continue;
        };
        let turn_key = spend.turn_key.clone();
        match link.report_spend(spend).await {
            Ok(refusal) => {
                if let Some(refusal) = refusal {
                    warn!(%refusal, turn_key, "the hub refused a spend report");
                }
                spends.answered(turn_key).await;
                retry = spends.first_retry;
            }
            Err(error) => {
                warn!(%error, turn_key, ?retry, "spend report failed; retrying");
                spends.failed(&turn_key);
                Timer::after(retry).await;
                retry = (retry * 2).min(MAX_REPORT_RETRY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId, SpaceId};
    use smol::Task;
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::{MAX_PENDING_SPENDS, Spends, report_through};
    use crate::peers::mail::{Answered, Directory, MailFuture, MailLink, TurnSpend};
    use crate::peers::settlement::Journal;
    use crate::peers::{Delivery, PeerInfo, STATUS_QUEUED, SendReceipt, SenderNode, lock, wall_ms};

    const NODE: &str = "node";
    const TURN_KEY: &str = "session/turn";
    const HUB_LOST: &str = "the hub link dropped";
    const SPENT_ELSEWHERE: &str = "the agent runs on another node";
    const MICROS: u64 = 1_500;

    type Answer = Result<Option<String>, String>;

    /// A hub that answers each spend report with the next scripted answer,
    /// and charges whatever is left once the script runs out.
    struct ScriptedHub {
        node: SenderNode,
        answers: Mutex<VecDeque<Answer>>,
        reports: Mutex<Vec<TurnSpend>>,
    }

    impl ScriptedHub {
        fn new(answers: Vec<Answer>) -> Arc<Self> {
            Arc::new(Self {
                node: SenderNode {
                    id: NODE.into(),
                    label: NODE.into(),
                },
                answers: Mutex::new(answers.into()),
                reports: Mutex::default(),
            })
        }
    }

    impl MailLink for ScriptedHub {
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

        fn report_spend(&self, spend: TurnSpend) -> MailFuture<'_, Answer> {
            lock(&self.reports).push(spend);
            let answer = lock(&self.answers).pop_front().unwrap_or(Ok(None));
            Box::pin(async move { answer })
        }
    }

    fn spend_of(turn_key: &str) -> TurnSpend {
        TurnSpend {
            agent: None,
            turn_key: turn_key.into(),
            chain: None,
            micros: MICROS,
            turns: 1,
        }
    }

    fn spend() -> TurnSpend {
        spend_of(TURN_KEY)
    }

    fn state() -> (TempDir, StateDir) {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_owned());
        (directory, state)
    }

    fn spends(state: &StateDir) -> Arc<Spends> {
        Spends::retrying(Journal::new(Some(state.clone())), Duration::ZERO)
    }

    fn report(spends: &Arc<Spends>, hub: &Arc<ScriptedHub>) -> Task<()> {
        smol::spawn(report_through(
            Arc::clone(spends),
            Arc::clone(hub) as Arc<dyn MailLink>,
        ))
    }

    fn journaled(spends: &Spends) -> usize {
        spends
            .journal
            .run(|journal| journal.owed_spends(NODE, wall_ms()))
            .unwrap()
            .len()
    }

    /// Waits until `hub` heard `reports` reports and nothing stays owed.
    async fn answered(spends: &Spends, hub: &ScriptedHub, reports: usize) {
        loop {
            let changed = spends.changed.listen();
            if lock(&hub.reports).len() >= reports && lock(&spends.pending).is_empty() {
                return;
            }
            changed.await;
        }
    }

    #[test_case(vec![Ok(None)]; "charged_at_once")]
    #[test_case(vec![Err(HUB_LOST.into()), Err(HUB_LOST.into()), Ok(None)]; "charged_after_the_hub_was_lost")]
    #[test_case(vec![Err(HUB_LOST.into()), Ok(Some(SPENT_ELSEWHERE.into()))]; "refused_for_good")]
    fn an_owed_spend_is_reported_until_the_hub_answers_it(answers: Vec<Answer>) {
        smol::block_on(async {
            let (_directory, state) = state();
            let tries = answers.len();
            let hub = ScriptedHub::new(answers);
            let spends = spends(&state);
            let _reporting = report(&spends, &hub);

            spends.owe(spend(), Some(NODE.into()));

            answered(&spends, &hub, tries).await;
            assert_eq!(*lock(&hub.reports), vec![spend(); tries]);
            assert_eq!(journaled(&spends), 0);
        });
    }

    #[test]
    fn a_restarted_node_reports_what_it_owed_on_the_next_link() {
        smol::block_on(async {
            let (_directory, state) = state();
            let before = spends(&state);
            before.owe(spend(), Some(NODE.into()));
            loop {
                let changed = before.changed.listen();
                if !lock(&before.pending).is_empty() {
                    break;
                }
                changed.await;
            }
            assert_eq!(journaled(&before), 1);
            drop(before);

            let restarted = spends(&state);
            let hub = ScriptedHub::new(Vec::new());
            let _reporting = report(&restarted, &hub);

            answered(&restarted, &hub, 1).await;
            assert_eq!(*lock(&hub.reports), [spend()]);
            assert_eq!(journaled(&restarted), 0);
        });
    }

    #[test]
    fn a_spend_owed_again_is_reported_once() {
        smol::block_on(async {
            let (_directory, state) = state();
            let spends = spends(&state);
            for _ in 0..2 {
                let kept = spends.keep(&spend(), Some(NODE.into()));
                spends.queue(spend(), kept);
            }
            let hub = ScriptedHub::new(Vec::new());
            let _reporting = report(&spends, &hub);

            answered(&spends, &hub, 1).await;
            assert_eq!(*lock(&hub.reports), [spend()]);
            assert_eq!(journaled(&spends), 0);
        });
    }

    #[test]
    fn a_kept_spend_past_the_memory_cap_is_reported_once_memory_drains() {
        smol::block_on(async {
            let (_directory, state) = state();
            let spends = spends(&state);
            lock(&spends.pending)
                .extend((0..MAX_PENDING_SPENDS).map(|index| spend_of(&index.to_string())));
            let kept = spends.keep(&spend(), Some(NODE.into()));
            spends.queue(spend(), kept);
            let hub = ScriptedHub::new(Vec::new());
            let _reporting = report(&spends, &hub);

            answered(&spends, &hub, MAX_PENDING_SPENDS + 1).await;
            let reports = lock(&hub.reports);
            assert_eq!(reports.len(), MAX_PENDING_SPENDS + 1);
            assert_eq!(reports.last(), Some(&spend()));
            assert_eq!(journaled(&spends), 0);
        });
    }
}
