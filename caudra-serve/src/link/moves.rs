//! Moving a session off the process of this machine that holds it, over
//! their link: the tenure the holder numbers each session it holds with, how
//! it answers a Move, and how the server of its state asks for one.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, SystemTime};

use caudra_agent::peers::{
    NOT_LISTED, PeerHost, RELEASE_BUSY, RELEASE_EXPIRED, RELEASE_REOPENED, RELEASE_TIMED_OUT,
    RELEASE_UNSAVED_EDITS, ReleaseFailure, ReleaseRequest, ReleaseWhen, TERMINAL_GONE,
    UNKNOWN_SESSION, deadline_at,
};
use caudra_link::control::{Counter, Message, MoveOutcome, MoveRefusal, MoveWhen};
use caudra_link::identity::{Locator, random_id};
use caudra_storage::id::SessionId;
use futures_util::future::BoxFuture;
use tokio::sync::oneshot;
use tokio::time;

use super::{HubLink, LinkHub, Linked, NodeKind, duration_ms, now_ms};
use crate::take_over::Releaser;

/// The tenure of each session a process holds, numbered anew each time it
/// comes to hold one or another process comes to run it, so a Move asked of
/// an earlier tenure is refused.
#[derive(Default)]
pub(crate) struct Tenures(Mutex<Book>);

#[derive(Default)]
struct Book {
    last: u64,
    held: HashMap<SessionId, (Option<Runner>, Counter)>,
}

/// The TUI linked to a node that runs a session the node holds for it, and
/// that TUI's own tenure of the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Runner {
    pub instance: Locator,
    pub tenure: Counter,
}

impl Tenures {
    /// Notes that the process holds `held` now and nothing else, each run by
    /// the process itself or by the TUI it names, and answers the tenure of
    /// each.
    pub(super) fn hold(
        &self,
        held: impl IntoIterator<Item = (SessionId, Option<Runner>)>,
    ) -> HashMap<SessionId, Counter> {
        let mut book = self.book();
        let mut kept = HashMap::new();
        for (session, runner) in held {
            let tenure = match book.held.get(&session) {
                Some((before, tenure)) if *before == runner => *tenure,
                _ => {
                    book.last += 1;
                    Counter(book.last)
                }
            };
            kept.insert(session, (runner, tenure));
        }
        let current = kept
            .iter()
            .map(|(session, (_, tenure))| (*session, *tenure))
            .collect();
        book.held = kept;
        current
    }

    fn of(&self, session: SessionId) -> Option<Counter> {
        self.book().held.get(&session).map(|(_, tenure)| *tenure)
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where a process hands a take-over of a session it holds: the loop that
/// lets go of it.
pub(crate) trait Releases: Send + Sync {
    /// Hands `request` on, or says why it cannot.
    fn hand(&self, request: ReleaseRequest) -> Result<(), &'static str>;
}

impl Releases for PeerHost {
    fn hand(&self, request: ReleaseRequest) -> Result<(), &'static str> {
        self.hand_release(request)
    }
}

/// What a process answers a Move with: which process it is, the tenure of
/// each session it holds, and where it hands a take-over, none where it
/// takes no Moves from the hub it serves.
#[derive(Clone)]
pub(crate) struct Moves {
    pub instance: Locator,
    pub tenures: Arc<Tenures>,
    pub releases: Option<Arc<dyn Releases>>,
}

/// A Move the server of this process's state asked of it.
pub(super) struct Asked {
    pub session: String,
    pub from_instance: Locator,
    pub expected_epoch: Counter,
    pub deadline_ms: Counter,
    pub when: MoveWhen,
}

impl Asked {
    /// Lets go of the session as asked, by the deadline, unless the process
    /// takes no Moves from this hub, the Move names another process or an
    /// earlier tenure, or the loop that lets go refuses.
    pub(super) async fn answer(self, moves: &Moves) -> MoveOutcome {
        let refused = |reason| MoveOutcome::Refused { reason };
        let Some(releases) = &moves.releases else {
            return refused(MoveRefusal::NotHeld);
        };
        let Ok(session) = self.session.parse::<SessionId>() else {
            return refused(MoveRefusal::NotHeld);
        };
        if self.from_instance != moves.instance {
            return refused(MoveRefusal::NotHeld);
        }
        match moves.tenures.of(session) {
            None => return refused(MoveRefusal::NotHeld),
            Some(tenure) if tenure != self.expected_epoch => {
                return refused(MoveRefusal::StaleEpoch);
            }
            Some(_) => {}
        }
        let deadline = deadline_at(self.deadline_ms.0);
        let Ok(within) = deadline.duration_since(SystemTime::now()) else {
            return MoveOutcome::TimedOut;
        };
        let (request, answer) = ReleaseRequest::new(session, release_when(&self.when), deadline);
        if let Err(reason) = releases.hand(request) {
            return outcome_of(reason);
        }
        match time::timeout(within, answer.recv_async()).await {
            Ok(Ok(Ok(write_version))) => MoveOutcome::Released { write_version },
            Ok(Ok(Err(reason))) => outcome_of(&reason),
            Ok(Err(_)) | Err(_) => MoveOutcome::TimedOut,
        }
    }
}

/// What a holder answers for the reason its loop refused a take-over.
fn outcome_of(reason: &str) -> MoveOutcome {
    let reason = match reason {
        RELEASE_UNSAVED_EDITS => MoveRefusal::UnsavedEdits,
        UNKNOWN_SESSION | NOT_LISTED => MoveRefusal::NotHeld,
        RELEASE_TIMED_OUT | RELEASE_EXPIRED => return MoveOutcome::TimedOut,
        _ => MoveRefusal::BusyTurn,
    };
    MoveOutcome::Refused { reason }
}

fn release_when(when: &MoveWhen) -> ReleaseWhen {
    match when {
        MoveWhen::Idle => ReleaseWhen::Idle,
        MoveWhen::Now => ReleaseWhen::Now,
    }
}

fn move_when(when: ReleaseWhen) -> MoveWhen {
    match when {
        ReleaseWhen::Idle => MoveWhen::Idle,
        ReleaseWhen::Now => MoveWhen::Now,
    }
}

/// A Move the server waits on: the process of node `node` asked, and where
/// its answer goes.
pub(super) struct Pending {
    node: String,
    instance: Locator,
    answer: oneshot::Sender<MoveOutcome>,
}

/// The linked process that announced a session, which a Move goes to, and
/// its tenure of it.
pub(super) struct Holding {
    node: String,
    instance: Locator,
    link: HubLink,
    epoch: Counter,
}

impl Holding {
    /// The process of node `id`, linked as `node` is, that holds `session`
    /// while its link is up.
    pub(super) fn of(id: &str, node: &Linked, session: SessionId) -> Option<Self> {
        let announced = node.sessions.get(&session).filter(|told| !told.offline)?;
        let attached = node
            .instances
            .iter()
            .find(|attached| attached.instance == announced.holder.instance)?;
        Some(Self {
            node: id.to_owned(),
            instance: attached.instance.clone(),
            link: attached.link.clone(),
            epoch: announced.epoch,
        })
    }
}

impl LinkHub {
    /// The process sharing this server's state that holds `session`.
    fn holding(&self, session: SessionId) -> Option<Holding> {
        self.linked()
            .iter()
            .filter(|(_, node)| node.kind == NodeKind::Local)
            .find_map(|(id, node)| Holding::of(id, node, session))
    }

    /// Asks `holding` to let go of `session` by its tenure, and waits for
    /// the answer until `within` passes or its link ends.
    pub(super) async fn ask_to_release(
        &self,
        holding: Holding,
        session: SessionId,
        when: ReleaseWhen,
        within: Duration,
    ) -> Result<Option<i64>, ReleaseFailure> {
        let op_id = random_id().map_err(|error| ReleaseFailure::Unavailable(error.to_string()))?;
        let (answer, answered) = oneshot::channel();
        let asked = Message::Move {
            op_id: op_id.clone(),
            session: session.to_string(),
            from_instance: holding.instance.clone(),
            to_instance: self.hello.instance.clone(),
            expected_epoch: holding.epoch,
            deadline_ms: Counter(now_ms() + duration_ms(within)),
            when: move_when(when),
        };
        self.pending_moves().insert(
            op_id.clone(),
            Pending {
                node: holding.node,
                instance: holding.instance,
                answer,
            },
        );
        let outcome = match holding.link.link.control().send(asked) {
            Ok(()) => time::timeout(within, answered).await.map(Result::ok),
            Err(_) => Ok(None),
        };
        self.pending_moves().remove(&op_id);
        match outcome {
            Err(_) => Err(ReleaseFailure::TimedOut),
            Ok(None) => Err(ReleaseFailure::Gone(TERMINAL_GONE.to_owned())),
            Ok(Some(MoveOutcome::Released { write_version })) => Ok(write_version),
            Ok(Some(MoveOutcome::TimedOut)) => Err(ReleaseFailure::TimedOut),
            Ok(Some(MoveOutcome::Refused { reason })) => Err(match reason {
                MoveRefusal::UnsavedEdits => ReleaseFailure::UnsavedEdits,
                MoveRefusal::NotHeld => ReleaseFailure::Refused(UNKNOWN_SESSION.to_owned()),
                MoveRefusal::BusyTurn => ReleaseFailure::Refused(RELEASE_BUSY.to_owned()),
                MoveRefusal::StaleEpoch => ReleaseFailure::Refused(RELEASE_REOPENED.to_owned()),
            }),
        }
    }

    /// Hands `outcome`, which process `instance` of node `id` answered for
    /// Move `op_id`, to the take-over waiting on it, if that one asked it.
    pub(super) fn moved(&self, id: &str, instance: &Locator, op_id: Locator, outcome: MoveOutcome) {
        let mut pending = self.pending_moves();
        if let Entry::Occupied(entry) = pending.entry(op_id)
            && entry.get().node == id
            && entry.get().instance == *instance
        {
            let _ = entry.remove().answer.send(outcome);
        }
    }

    /// Ends every Move process `instance` of node `id` was asked, as its link
    /// ended.
    pub(super) fn forget_moves(&self, id: &str, instance: &Locator) {
        self.pending_moves()
            .retain(|_, pending| pending.node != id || pending.instance != *instance);
    }

    fn pending_moves(&self) -> MutexGuard<'_, HashMap<Locator, Pending>> {
        self.moves.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Releaser for Weak<LinkHub> {
    fn release(
        &self,
        session: SessionId,
        when: ReleaseWhen,
        within: Duration,
    ) -> BoxFuture<'_, Result<Option<i64>, ReleaseFailure>> {
        Box::pin(async move {
            let hub = self.upgrade().ok_or(ReleaseFailure::NotListed)?;
            let holding = hub.holding(session).ok_or(ReleaseFailure::NotListed)?;
            hub.ask_to_release(holding, session, when, within).await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use caudra_agent::peers::{ReleaseRequest, UNKNOWN_SESSION};
    use caudra_link::control::{Counter, MoveOutcome, MoveRefusal, MoveWhen};
    use caudra_link::identity::random_id;
    use caudra_storage::id::SessionId;
    use test_case::test_case;

    use super::{Asked, Moves, Releases, Runner, Tenures};
    use crate::link::{duration_ms, now_ms};

    const WRITE_VERSION: i64 = 17;
    const WITHIN: Duration = Duration::from_secs(10);
    const EXPIRED_MS: u64 = 1;

    /// A terminal that answers each take-over at once, as `answer` says.
    struct Answering {
        answer: Result<Option<i64>, String>,
        asked: Mutex<Vec<SessionId>>,
    }

    impl Releases for Answering {
        fn hand(&self, request: ReleaseRequest) -> Result<(), &'static str> {
            self.asked.lock().unwrap().push(request.session());
            match self.answer.clone() {
                Ok(write_version) => request.released(write_version),
                Err(reason) => request.refuse(reason),
            }
            Ok(())
        }
    }

    fn holding(session: SessionId, answer: Result<Option<i64>, String>) -> (Moves, Arc<Answering>) {
        let terminal = Arc::new(Answering {
            answer,
            asked: Mutex::default(),
        });
        let moves = Moves {
            instance: random_id().unwrap(),
            tenures: Arc::default(),
            releases: Some(Arc::clone(&terminal) as Arc<dyn Releases>),
        };
        moves.tenures.hold([(session, None)]);
        (moves, terminal)
    }

    fn asked(moves: &Moves, session: SessionId) -> Asked {
        Asked {
            session: session.to_string(),
            from_instance: moves.instance.clone(),
            expected_epoch: moves.tenures.of(session).unwrap(),
            deadline_ms: Counter(now_ms() + duration_ms(WITHIN)),
            when: MoveWhen::Idle,
        }
    }

    #[test]
    fn a_session_held_again_gets_a_later_tenure_and_keeps_it_while_held() {
        let tenures = Tenures::default();
        let (session, other) = (SessionId::generate(), SessionId::generate());

        let first = tenures.hold([(session, None)])[&session];
        let kept = tenures.hold([(session, None), (other, None)])[&session];
        tenures.hold([(other, None)]);
        let again = tenures.hold([(session, None), (other, None)])[&session];

        assert_eq!(kept, first);
        assert!(again > first, "{again:?} {first:?}");
    }

    #[test_case(Some((0, 1)), Some((0, 1)), false ; "the_same_tui_in_the_same_tenure")]
    #[test_case(Some((0, 1)), Some((1, 1)), true ; "another_tui")]
    #[test_case(Some((0, 1)), Some((0, 2)), true ; "the_same_tui_in_a_later_tenure")]
    #[test_case(Some((0, 1)), None, true ; "the_process_itself_after_a_tui")]
    #[test_case(None, Some((0, 1)), true ; "a_tui_after_the_process_itself")]
    fn a_session_whose_runner_changes_gets_a_later_tenure(
        before: Option<(usize, u64)>,
        after: Option<(usize, u64)>,
        later: bool,
    ) {
        let tenures = Tenures::default();
        let session = SessionId::generate();
        let tuis = [random_id().unwrap(), random_id().unwrap()];
        let runner = |run: Option<(usize, u64)>| {
            run.map(|(tui, tenure)| Runner {
                instance: tuis[tui].clone(),
                tenure: Counter(tenure),
            })
        };

        let first = tenures.hold([(session, runner(before))])[&session];
        let then = tenures.hold([(session, runner(after))])[&session];

        assert_eq!(then > first, later, "{then:?} {first:?}");
    }

    #[tokio::test]
    async fn the_holder_lets_go_as_its_terminal_does() {
        let session = SessionId::generate();
        let (moves, terminal) = holding(session, Ok(Some(WRITE_VERSION)));

        let outcome = asked(&moves, session).answer(&moves).await;

        assert_eq!(
            outcome,
            MoveOutcome::Released {
                write_version: Some(WRITE_VERSION)
            }
        );
        assert_eq!(*terminal.asked.lock().unwrap(), [session]);
    }

    #[test_case(|asked: &mut Asked| asked.expected_epoch = Counter(asked.expected_epoch.0 + 1), MoveOutcome::Refused { reason: MoveRefusal::StaleEpoch }; "stale_epoch")]
    #[test_case(|asked: &mut Asked| asked.from_instance = random_id().unwrap(), MoveOutcome::Refused { reason: MoveRefusal::NotHeld }; "another_process")]
    #[test_case(|asked: &mut Asked| asked.session = SessionId::generate().to_string(), MoveOutcome::Refused { reason: MoveRefusal::NotHeld }; "another_session")]
    #[test_case(|asked: &mut Asked| asked.deadline_ms = Counter(EXPIRED_MS), MoveOutcome::TimedOut; "past_its_deadline")]
    #[tokio::test]
    async fn the_holder_refuses_a_move_it_cannot_answer_without_asking_its_terminal(
        changed: fn(&mut Asked),
        refused: MoveOutcome,
    ) {
        let session = SessionId::generate();
        let (moves, terminal) = holding(session, Ok(Some(WRITE_VERSION)));
        let mut move_asked = asked(&moves, session);
        changed(&mut move_asked);

        let outcome = move_asked.answer(&moves).await;

        assert_eq!(outcome, refused);
        assert!(terminal.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_process_that_takes_no_moves_from_a_hub_holds_nothing_for_it() {
        let session = SessionId::generate();
        let (mut moves, terminal) = holding(session, Err(UNKNOWN_SESSION.to_owned()));
        let move_asked = asked(&moves, session);
        moves.releases = None;

        let outcome = move_asked.answer(&moves).await;

        assert_eq!(
            outcome,
            MoveOutcome::Refused {
                reason: MoveRefusal::NotHeld
            }
        );
        assert!(terminal.asked.lock().unwrap().is_empty());
    }
}
