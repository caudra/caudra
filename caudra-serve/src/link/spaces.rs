//! Which linked machines may hold sessions while the hub's spaces are in use:
//! only those that apply the spaces, as each says on its `projects` channel.
//! What opens a session on a machine asks its [`MachineGate`], and so do mail
//! for a conversation that is open there and an agent's call to a computer.

use std::collections::BTreeSet;
use std::mem;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use caudra_agent::projects::sync::{SpacesReport, TreeRefusal, tell_changed};
use caudra_config::spaces::SpaceContext;
use caudra_link::{CloseCode, Management};
use caudra_storage::StateDir;
use caudra_storage::spaces::GENERAL;
use futures_lite::future;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::{self, MissedTickBehavior};

use super::linked::POLICY_WAIT;
use super::{LinkHub, Linked, NodeKind, blocking};

/// How often the hub looks for spaces that another process changed.
const LOOK_INTERVAL: Duration = Duration::from_secs(1);
pub(super) const UNREAD: &str = "could not read whether the spaces of this hub are in use";

/// The spaces of this hub, as far as its machines follow them.
pub(crate) struct HubSpaces {
    state: StateDir,
    /// General, once a look entered it.
    general: Mutex<Option<SpaceContext>>,
    /// Whether the last look found the spaces in use.
    used: watch::Sender<bool>,
    /// Whether the last look could not read them, which the log then says.
    unread: AtomicBool,
}

impl HubSpaces {
    pub(crate) fn new(state: StateDir) -> Self {
        Self {
            state,
            general: Mutex::default(),
            used: watch::Sender::default(),
            unread: AtomicBool::default(),
        }
    }

    /// Whether the spaces are in use, which they count as while they cannot
    /// be read. Tells them to every machine once they changed since the last
    /// look. Blocks.
    pub(crate) fn look(&self) -> bool {
        let mut general = self.general.lock().unwrap_or_else(PoisonError::into_inner);
        let seen = general
            .as_ref()
            .map(|general| general.held().tree().revision());
        let view = match general.as_ref() {
            Some(general) => general.current(),
            None => SpaceContext::enter(&self.state, None, GENERAL)
                .map(|entered| general.insert(entered).held()),
        };
        let view = match view {
            Ok(view) => view,
            Err(error) => {
                if !self.unread.swap(true, Ordering::Relaxed) {
                    tracing::warn!(%error, "{UNREAD}");
                }
                return true;
            }
        };
        self.unread.store(false, Ordering::Relaxed);
        let used = view.tree().is_used();
        if seen != Some(view.tree().revision()) {
            self.used
                .send_if_modified(|was| mem::replace(was, used) != used);
            tell_changed();
        }
        used
    }

    /// [`Self::look`], off the async runtime.
    pub(crate) async fn in_use(self: &Arc<Self>) -> bool {
        let spaces = Arc::clone(self);
        blocking(move || spaces.look()).await.unwrap_or(true)
    }
}

/// Where a machine stands with the hub's spaces.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum TreeState {
    /// It has not said yet, over the link it has now.
    #[default]
    Waiting,
    Applied,
    TooOld,
    NotManaged,
    OwnSpaces,
    Failed,
}

impl TreeState {
    /// Why the machine called `node` gets no session, unless it applies the
    /// spaces.
    fn blocked(self, node: &str) -> Option<String> {
        Some(match self {
            Self::Applied => return None,
            Self::Waiting => format!(
                "{node} has not applied your spaces and limits yet. Try again in a moment. If that does not help, update Caudra on {node}."
            ),
            Self::TooOld => format!(
                "Update Caudra on {node} so that agents can work there. Its version does not know spaces and limits."
            ),
            Self::NotManaged => format!(
                "Let this hub manage {node} so that agents can work there. Spaces and limits apply only on machines that this hub manages."
            ),
            Self::OwnSpaces => format!(
                "{node} has spaces, limits or a permission mode of its own. To keep them, stop managing {node} from this hub. To use the spaces of this hub there, stop managing it, delete or reset them there, then manage it again."
            ),
            Self::Failed => format!(
                "{node} could not apply the spaces and limits of this hub. It keeps the last ones it could read, and its log says why."
            ),
        })
    }
}

/// What the hub knows of its spaces on one machine.
#[derive(Default)]
pub(super) struct MachineSpaces {
    /// Whether the machine's version knows spaces.
    known: bool,
    /// What the machine last said became of them, over the link it has now.
    reported: Option<TreeState>,
    /// The last revision of them that the machine applied.
    confirmed: Option<u64>,
    state: watch::Sender<TreeState>,
}

impl MachineSpaces {
    /// Starts over for a link that carries channels, of a version that knows
    /// spaces when `known`.
    pub(super) fn relinked(&mut self, known: bool) {
        self.known = known;
        self.reported = None;
    }

    /// Notes a link that carries no channels, over which a machine says only
    /// whether its version knows spaces. While another process of it serves
    /// sessions, the version of that one counts.
    pub(super) fn introduced(&mut self, known: bool) {
        self.known |= known;
    }

    /// Takes what the machine says. A report that names neither a revision nor
    /// a refusal says nothing new. True when the machine came to another
    /// revision, which may let in what it refused before.
    fn hear(&mut self, report: &SpacesReport) -> bool {
        let before = self.confirmed;
        self.confirmed = report.applied.or(before);
        self.reported = match report.refused {
            Some(TreeRefusal::OwnSpaces) => Some(TreeState::OwnSpaces),
            Some(TreeRefusal::Failed) => Some(TreeState::Failed),
            None => report.applied.map(|_| TreeState::Applied).or(self.reported),
        };
        self.confirmed != before
    }

    /// Counts the machine no longer as one that applies the spaces, unless the
    /// last revision of them that it applied is `sent`.
    fn doubt(&mut self, sent: u64) {
        if self.confirmed != Some(sent) {
            self.reported
                .take_if(|reported| *reported == TreeState::Applied);
        }
    }

    /// Works out where the machine stands, managed by this hub as `management`
    /// says. What it said before counts no more once it was not. True when it
    /// came to apply the spaces just now.
    pub(super) fn settle(&mut self, management: Management) -> bool {
        let managed = management == Management::Managing;
        if !managed {
            self.reported = None;
        }
        let now = if !self.known {
            TreeState::TooOld
        } else if !managed {
            TreeState::NotManaged
        } else {
            self.reported.unwrap_or_default()
        };
        self.state
            .send_if_modified(|state| mem::replace(state, now) != now)
            && now == TreeState::Applied
    }
}

/// A linked machine that may hold no session while the hub's spaces are in
/// use.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Unfit {
    node: String,
    /// Why, as the page is told.
    blocked: String,
}

/// Where a machine stands with the hub's spaces, as the page is told.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct SpacesView {
    /// The last revision of them that the machine applied.
    pub confirmed: Option<u64>,
    /// Why no session opens on the machine, while it is linked and none does.
    pub blocked: Option<String>,
}

impl Linked {
    /// Why it may hold no session while the hub's spaces are in use, as long
    /// as it is linked.
    fn unfit(&self) -> Option<String> {
        self.serving().next()?;
        self.spaces.state.borrow().blocked(&self.label)
    }
}

impl LinkHub {
    pub(crate) fn spaces(&self) -> &Arc<HubSpaces> {
        &self.spaces
    }

    /// What guards `machine`. Nothing guards a process of this machine, which
    /// reads the hub's own spaces.
    pub(super) fn gate(&self, machine: &Linked) -> MachineGate {
        MachineGate((machine.kind == NodeKind::Remote).then(|| Guarded {
            name: machine.label.clone(),
            spaces: Arc::clone(&self.spaces),
            used: self.spaces.used.subscribe(),
            state: machine.spaces.state.subscribe(),
        }))
    }

    /// Where `machine`, or one that has not linked since the hub started,
    /// stands with the hub's spaces. `None` while they are not in use, and for
    /// a process of this machine.
    pub(super) fn spaces_on(&self, machine: Option<&Linked>) -> Option<SpacesView> {
        if !*self.spaces.used.borrow() {
            return None;
        }
        let Some(machine) = machine else {
            return Some(SpacesView::default());
        };
        (machine.kind == NodeKind::Remote).then(|| SpacesView {
            confirmed: machine.spaces.confirmed,
            blocked: machine.unfit(),
        })
    }

    /// The linked machines that hold no more sessions once the spaces are in
    /// use.
    pub(crate) fn unfit(&self) -> BTreeSet<Unfit> {
        let linked = self.linked();
        let remote = linked
            .iter()
            .filter(|(_, machine)| machine.kind == NodeKind::Remote);
        remote
            .filter_map(|(node, machine)| {
                Some(Unfit {
                    blocked: machine.unfit()?,
                    node: node.clone(),
                })
            })
            .collect()
    }

    /// Tells the linked machines of spaces that another process changed, and
    /// offers them the mail that waited for the spaces once none are in use,
    /// until the hub stops.
    pub(crate) async fn watch_spaces(self: Arc<Self>) {
        let mut used = self.spaces.used.subscribe();
        let mut looks = time::interval(LOOK_INTERVAL);
        looks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = self.stop.cancelled() => return,
                _ = looks.tick() => {
                    if !self.linked_machines().is_empty() {
                        self.spaces.in_use().await;
                    }
                }
                Ok(()) = used.changed() => {
                    if !*used.borrow_and_update() {
                        for id in self.linked_machines() {
                            self.offer_waiting_mail(&id);
                        }
                    }
                }
            }
        }
    }

    /// The machines besides this one that have a process linked.
    fn linked_machines(&self) -> Vec<String> {
        self.linked()
            .iter()
            .filter(|(_, machine)| {
                machine.kind == NodeKind::Remote && !machine.instances.is_empty()
            })
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Fails with why machine `id` does not apply the hub's spaces while they
    /// are in use, as [`MachineGate::ready`] does.
    #[cfg(caudra_computers)]
    pub(crate) async fn ready(&self, id: &str) -> Result<(), String> {
        let gate = self.linked().get(id).map(|machine| self.gate(machine));
        gate.unwrap_or_default().ready().await
    }

    /// Why machine `id` may hold no session now.
    pub(super) fn blocked(&self, id: &str) -> Option<String> {
        self.gate(self.linked().get(id)?).blocked()
    }

    /// Notes what machine `id` says became of the hub's spaces there, and
    /// offers it the mail that waited until it applied them, or that it refused
    /// under older ones.
    pub(super) fn note_spaces(&self, id: &str, report: &SpacesReport) {
        let applied = {
            let mut linked = self.linked();
            let Some(machine) = linked.get_mut(id) else {
                return;
            };
            let applied = machine.spaces.hear(report);
            machine.spaces.settle(machine.management) || applied
        };
        if applied {
            self.offer_waiting_mail(id);
        }
        self.changed.notify_one();
    }

    /// Holds sessions back from machine `id`, which was last sent revision
    /// `sent` of the hub's spaces and did not apply it, until it says again that
    /// it applied them.
    pub(super) fn doubt_spaces(&self, id: &str, sent: u64) {
        if let Some(machine) = self.linked().get_mut(id) {
            machine.spaces.doubt(sent);
            machine.spaces.settle(machine.management);
        }
        self.changed.notify_one();
    }
}

/// Lets a session reach a machine, and keeps it there, only while the hub's
/// spaces are not in use or the machine applies them. The default one guards
/// nothing.
#[derive(Clone, Default)]
pub(crate) struct MachineGate(Option<Guarded>);

#[derive(Clone)]
struct Guarded {
    name: String,
    spaces: Arc<HubSpaces>,
    used: watch::Receiver<bool>,
    state: watch::Receiver<TreeState>,
}

impl MachineGate {
    /// Why the machine may hold no session, as far as the hub knows without
    /// looking again.
    fn blocked(&self) -> Option<String> {
        let guarded = self.0.as_ref()?;
        let used = *guarded.used.borrow();
        let state = *guarded.state.borrow();
        used.then(|| state.blocked(&guarded.name)).flatten()
    }

    /// Fails with why the machine may hold no session. Gives one that linked
    /// just now up to [`POLICY_WAIT`] to say that it applied the spaces.
    pub(super) async fn ready(&self) -> Result<(), String> {
        let Some(guarded) = &self.0 else {
            return Ok(());
        };
        if !guarded.spaces.in_use().await {
            return Ok(());
        }
        let mut state = guarded.state.clone();
        let said = state.wait_for(|state| *state != TreeState::Waiting);
        let _ = time::timeout(POLICY_WAIT, said).await;
        let state = *state.borrow();
        match state.blocked(&guarded.name) {
            None => Ok(()),
            Some(blocked) => {
                tracing::debug!(node = %guarded.name, ?state, "a machine gets no session while it does not apply the hub's spaces");
                Err(blocked)
            }
        }
    }

    /// Resolves with what ends a session on the machine, once it may hold none
    /// any more.
    pub(super) async fn lost(mut self) -> CloseCode {
        while let Some(guarded) = &mut self.0 {
            let changed = tokio::select! {
                changed = guarded.used.changed() => changed,
                changed = guarded.state.changed() => changed,
            };
            if changed.is_err() {
                break;
            }
            if self.ready().await.is_err() {
                return CloseCode::PolicyDenied;
            }
        }
        future::pending().await
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_storage::sessions::SessionDatabase;
    use test_case::test_case;
    use tokio::time::Instant;

    use super::*;
    use crate::test_server::private_dir;

    const NAME: &str = "Caudra";
    const MACHINE: &str = "studio";
    const FILE: &str = "state";
    const REVISION: u64 = 3;
    const SILENT: &str = "studio has not applied your spaces and limits yet. Try again in a moment. If that does not help, update Caudra on studio.";

    fn report(refused: Option<TreeRefusal>) -> SpacesReport {
        SpacesReport {
            applied: Some(REVISION),
            refused,
            ..SpacesReport::default()
        }
    }

    fn state(machine: &MachineSpaces) -> TreeState {
        *machine.state.borrow()
    }

    #[test_case(true, Management::Managing, SpacesReport::default(), TreeState::Waiting; "silent")]
    #[test_case(true, Management::Managing, report(None), TreeState::Applied; "applied")]
    #[test_case(true, Management::Managing, report(Some(TreeRefusal::OwnSpaces)), TreeState::OwnSpaces; "spaces_of_its_own")]
    #[test_case(true, Management::Managing, report(Some(TreeRefusal::Failed)), TreeState::Failed; "failed")]
    #[test_case(true, Management::Operational, report(None), TreeState::NotManaged; "not_managed")]
    #[test_case(false, Management::Operational, report(None), TreeState::TooOld; "too_old")]
    fn a_machine_stands_where_it_says_it_does(
        known: bool,
        management: Management,
        report: SpacesReport,
        expected: TreeState,
    ) {
        let mut machine = MachineSpaces::default();
        machine.relinked(known);
        machine.hear(&report);

        assert_eq!(machine.settle(management), expected == TreeState::Applied);
        assert_eq!(state(&machine), expected);
    }

    #[test_case(Some(REVISION), false; "the_same_one")]
    #[test_case(Some(REVISION + 1), true; "another_one")]
    #[test_case(None, false; "none")]
    fn a_machine_that_came_to_another_revision_is_offered_mail_again(
        applied: Option<u64>,
        offered: bool,
    ) {
        let mut machine = MachineSpaces::default();
        machine.hear(&report(None));

        let next = SpacesReport {
            applied,
            ..SpacesReport::default()
        };
        assert_eq!(machine.hear(&next), offered);
    }

    #[test]
    fn what_a_machine_said_holds_until_its_link_or_its_hub_changes() {
        let mut machine = MachineSpaces::default();
        machine.relinked(true);
        machine.hear(&report(Some(TreeRefusal::Failed)));
        machine.hear(&report(None));
        machine.settle(Management::Managing);

        machine.hear(&SpacesReport::default());
        assert!(!machine.settle(Management::Managing));
        assert_eq!(state(&machine), TreeState::Applied);
        assert_eq!(machine.confirmed, Some(REVISION));

        machine.settle(Management::OptedOut);
        machine.settle(Management::Managing);
        assert_eq!(state(&machine), TreeState::Waiting);

        machine.hear(&report(None));
        machine.relinked(true);
        machine.settle(Management::Managing);
        assert_eq!(state(&machine), TreeState::Waiting);
    }

    /// The gate of a machine that has not said anything, on a hub with one
    /// space, and what the machine says.
    fn silent(state: StateDir) -> (watch::Sender<TreeState>, MachineGate) {
        let database = SessionDatabase::open_state(&state).unwrap();
        database.spaces().made(NAME);
        let spaces = Arc::new(HubSpaces::new(state));
        let machine = watch::Sender::default();
        let gate = MachineGate(Some(Guarded {
            name: MACHINE.to_owned(),
            used: spaces.used.subscribe(),
            spaces,
            state: machine.subscribe(),
        }));
        (machine, gate)
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_machine_is_refused_after_a_while() {
        let directory = private_dir();
        let (_machine, gate) = silent(StateDir::from_path(directory.path().to_path_buf()));
        let asked = Instant::now();

        assert_eq!(gate.ready().await, Err(SILENT.to_owned()));
        assert!(asked.elapsed() >= POLICY_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_waits_for_a_machine_that_linked_just_now() {
        let directory = private_dir();
        let (machine, gate) = silent(StateDir::from_path(directory.path().to_path_buf()));

        let (ready, ()) = tokio::join!(gate.ready(), async {
            time::sleep(POLICY_WAIT / 2).await;
            machine.send_replace(TreeState::Applied);
        });

        assert_eq!(ready, Ok(()));
    }

    #[test]
    fn spaces_that_cannot_be_read_count_as_used() {
        let directory = private_dir();
        let file = directory.path().join(FILE);
        fs::write(&file, FILE).unwrap();

        assert!(HubSpaces::new(StateDir::from_path(file)).look());
    }
}
