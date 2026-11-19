//! What a host's sessions spent, owed to the hub until it charges it. The
//! hub charges each turn key once, so a report sent again, on this link or
//! the next, is never charged twice.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_io::Timer;
use event_listener::Event;
use tracing::warn;

use super::lock;
use super::mail::{MailLink, TurnSpend};

/// Reports kept in memory. Past it the oldest is dropped uncharged.
const MAX_PENDING_SPENDS: usize = 1_024;
const FIRST_REPORT_RETRY: Duration = Duration::from_secs(1);
const MAX_REPORT_RETRY: Duration = Duration::from_secs(60);

pub(super) struct Spends {
    pending: Mutex<VecDeque<TurnSpend>>,
    changed: Event,
    first_retry: Duration,
}

impl Spends {
    pub(super) fn new() -> Arc<Self> {
        Self::retrying(FIRST_REPORT_RETRY)
    }

    fn retrying(first_retry: Duration) -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::default(),
            changed: Event::new(),
            first_retry,
        })
    }

    /// Owes the hub `spend` until a link reports it.
    pub(super) fn owe(&self, spend: TurnSpend) {
        let mut pending = lock(&self.pending);
        if pending.len() >= MAX_PENDING_SPENDS
            && let Some(dropped) = pending.pop_front()
        {
            warn!(
                turn_key = dropped.turn_key,
                micros = dropped.micros,
                "spend reports full; the oldest goes uncharged"
            );
        }
        pending.push_back(spend);
        drop(pending);
        self.changed.notify(usize::MAX);
    }

    fn reported(&self, turn_key: &str) {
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
/// link. Waits while nothing is owed, and backs off while the hub refuses.
pub(super) async fn report_through(spends: Arc<Spends>, link: Arc<dyn MailLink>) {
    let mut retry = spends.first_retry;
    loop {
        let changed = spends.changed.listen();
        let next = lock(&spends.pending).front().cloned();
        let Some(spend) = next else {
            changed.await;
            continue;
        };
        let turn_key = spend.turn_key.clone();
        match link.report_spend(spend).await {
            Ok(refusal) => {
                if let Some(refusal) = refusal {
                    warn!(%refusal, turn_key, "the hub refused a spend report");
                }
                spends.reported(&turn_key);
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

    use caudra_storage::id::SessionId;
    use test_case::test_case;

    use super::{Spends, report_through};
    use crate::peers::mail::{Directory, MailFuture, MailLink, TurnSpend};
    use crate::peers::{Delivery, PeerInfo, STATUS_QUEUED, SendReceipt, SenderNode, lock};

    const NODE: &str = "node";
    const TURN_KEY: &str = "session/turn";
    const HUB_LOST: &str = "the hub link dropped";
    const SPENT_ELSEWHERE: &str = "the agent runs on another node";
    const MICROS: u64 = 1_500;

    /// A hub that answers each spend report with the next scripted answer.
    struct ScriptedHub {
        node: SenderNode,
        answers: Mutex<VecDeque<Result<Option<String>, String>>>,
        reports: Mutex<Vec<TurnSpend>>,
    }

    impl MailLink for ScriptedHub {
        fn node(&self) -> &SenderNode {
            &self.node
        }

        fn directory(&self) -> MailFuture<'_, Result<Directory, String>> {
            Box::pin(async { Ok(Directory::default()) })
        }

        fn send(&self, _target: String, delivery: Delivery) -> MailFuture<'_, SendReceipt> {
            Box::pin(async move { SendReceipt::new(STATUS_QUEUED, &delivery.message_id, None) })
        }

        fn roster(&self, _peers: Vec<PeerInfo>) -> MailFuture<'_, ()> {
            Box::pin(async {})
        }

        fn claim(
            &self,
            _session: SessionId,
            _handle: String,
        ) -> MailFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn report_spend(&self, spend: TurnSpend) -> MailFuture<'_, Result<Option<String>, String>> {
            lock(&self.reports).push(spend);
            let answer = lock(&self.answers).pop_front().unwrap();
            Box::pin(async move { answer })
        }
    }

    fn spend() -> TurnSpend {
        TurnSpend {
            agent: None,
            turn_key: TURN_KEY.into(),
            chain: None,
            micros: MICROS,
            turns: 1,
        }
    }

    #[test_case(vec![Ok(None)]; "charged_at_once")]
    #[test_case(vec![Err(HUB_LOST.into()), Err(HUB_LOST.into()), Ok(None)]; "charged_after_the_hub_was_lost")]
    #[test_case(vec![Err(HUB_LOST.into()), Ok(Some(SPENT_ELSEWHERE.into()))]; "refused_for_good")]
    fn an_owed_spend_is_reported_until_the_hub_answers_it(
        answers: Vec<Result<Option<String>, String>>,
    ) {
        smol::block_on(async {
            let tries = answers.len();
            let hub = Arc::new(ScriptedHub {
                node: SenderNode {
                    id: NODE.into(),
                    label: NODE.into(),
                },
                answers: Mutex::new(answers.into()),
                reports: Mutex::default(),
            });
            let spends = Spends::retrying(Duration::ZERO);
            let _reporting = smol::spawn(report_through(
                Arc::clone(&spends),
                Arc::clone(&hub) as Arc<dyn MailLink>,
            ));

            spends.owe(spend());

            loop {
                let changed = spends.changed.listen();
                if lock(&spends.pending).is_empty() {
                    break;
                }
                changed.await;
            }
            assert_eq!(*lock(&hub.reports), vec![spend(); tries]);
        });
    }
}
