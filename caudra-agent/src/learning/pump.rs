//! When a learner runs. A runtime keeps one [`Learner`] per project. Every
//! settled turn nudges it; once the session has been idle a while, it checks
//! whether enough has happened since the project's last run, takes the
//! project's lease so no other process learns it at once, and runs.
//!
//! The cursor moves only for a run that finished and applied all it could,
//! so a failed or conflicting run leaves its history for the next one.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use caudra_config::LearningTarget;
use caudra_config::decisions::FeatureMode;
use caudra_config::spaces::SpaceContext;
use caudra_providers::Billing;
use caudra_storage::StateDir;
use caudra_storage::history_search::{HistoryRef, HistoryScope};
use caudra_storage::id::OwnerId;
pub use caudra_storage::learning::SKIPPED;
use caudra_storage::learning::{
    FinishedRun, LEARN, LearningEdit, LearningProject, LearningRun, LearningStore, RunCap,
};
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::projects::local_project_id;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::spaces::{Access, GENERAL};
use caudra_storage::usage_ledger::LedgerPurpose;
use flume::{Receiver, Sender};
use futures_lite::future;
use serde_json::json;
use smol::{Task, Timer};
use thiserror::Error;
use tracing::{debug, info, warn};

use super::apply::{self, ApplyError, Dropped, Evidence, Report, RunCounts, SharedGround};
use super::digest::{self, Digest, Entry};
use super::runner::{self, RUN_TIMEOUT, Shown, SpendFiler};
use super::skills::{self, SkillDraft, SkillGround, SkillItem, SkillRemoval};
use super::targets::{self, InstructionFile};
use super::{LearnedNotice, LearnerActivity, LearnerStep};
use crate::agent::sees_learned_instructions;
use crate::agent::task_runner::TaskHostContext;
use crate::decisions::{DecisionContext, DecisionFeature, Decisions};
use crate::history::{HistoryProject, HistoryStore, QUERY_CATCH_UP_BUDGET};
use crate::memory::collections::{Collections, SharedStore};
use crate::memory::store::{MemoryError, MemoryStore, local_id_of_scope, now_ms};
use crate::memory::visibility::{local_access, session_resolver};
use crate::permissions::{changeable, changeable_by_agents};
use crate::projects::bound_folders;
use crate::session::control::LearnerControl;
use crate::types::AgentEvent;

mod dreaming;
mod placement;

use dreaming::DreamCue;
pub use dreaming::{MAX_DREAMS_PER_DAY, NOTHING_TO_DREAM};

pub const MIN_USER_MESSAGES: usize = 10;
pub const MIN_INTERVAL: Duration = Duration::from_secs(2 * 60 * 60);
pub const BACKLOG_INTERVAL: Duration = Duration::from_secs(10 * 60);
pub const IDLE_GRACE: Duration = Duration::from_secs(60);
pub const BOOTSTRAP_WINDOW: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Learner runs one project may start a day. Dreams count apart, so a
/// dream catching up never takes the learner's runs.
pub const MAX_RUNS_PER_DAY: usize = 8;
/// Runs of either kind one project may start a day.
const RUNS_PER_DAY: usize = MAX_RUNS_PER_DAY + MAX_DREAMS_PER_DAY;
/// While a project has no memory notes, the learner runs after this many
/// typed messages and [`BACKLOG_INTERVAL`] apart, so the first notes come
/// early and later sessions have examples to follow.
pub const EMPTY_MEMORY_USER_MESSAGES: usize = 3;
/// How many runs a day may take the empty-memory pace.
pub const EMPTY_MEMORY_RUNS_PER_DAY: usize = 2;
/// History this recent is left for the next run, so a turn still being
/// written is never read half done.
pub const SETTLE: Duration = Duration::from_secs(60);
/// Longer than any run takes, its pre-screen, its learner, and the learner's
/// wind-down together, so a lease outlives its run only when the process
/// holding it died.
pub const LEASE: Duration = Duration::from_secs(30 * 60);
/// How long a learner stopped at [`RUN_TIMEOUT`] gets to wind down before
/// the run is given up.
pub const STOP_GRACE: Duration = Duration::from_secs(60);
pub const LEARNED: &str = "learned";
/// Finished, with more history left than one digest holds.
pub const PARTIAL: &str = "partial";
/// Finished, but a file changed under it, so its history is read again.
pub const CONFLICT: &str = "conflict";
/// A dream that finished while history could not be read, so the notes it
/// left unresolved stay on the worklist for a later one.
pub const DEFERRED: &str = "deferred";
pub const FAILED: &str = "failed";
pub const NOTHING_SALIENT: &str = "the pre-screen judged every item routine";
pub const INDEX_BEHIND: &str = "the history index is not up to date";
pub const HISTORY_UNREADABLE: &str = "the history could not be read";
pub const PAUSED: &str = "paused";
pub const DAILY_CAP: &str = "daily cap reached";
pub const TOO_SOON: &str = "too soon after the last run";
pub const TIMED_OUT: &str = "the learner timed out";
pub const LEASE_LOST: &str = "another Caudra process took over learning this project";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Items one run reads, oldest first; the rest wait for the next.
const TIMELINE_LIMIT: usize = 20_000;
/// Items the pre-screen scores per run, oldest first; the rest keep their
/// signal's priority.
const MAX_SCREENED: usize = 128;
/// How long the pre-screen may take in all.
pub const SCREEN_TIME: Duration = Duration::from_secs(3 * 60);
/// Unanswered decisions in a row after which the pre-screen gives up.
pub const MAX_MISSES: usize = 3;

/// Whether a project's learner takes the empty-memory pace.
fn early(empty_memory: bool, runs_today: usize) -> bool {
    empty_memory && runs_today < EMPTY_MEMORY_RUNS_PER_DAY
}

/// How many typed messages a run waits for.
pub fn min_user_messages(empty_memory: bool, runs_today: usize) -> usize {
    match early(empty_memory, runs_today) {
        true => EMPTY_MEMORY_USER_MESSAGES,
        false => MIN_USER_MESSAGES,
    }
}

/// Why a project's learner waits rather than runs, `None` when it may run.
/// A forced run skips the spacing between runs but never a pause or the
/// daily cap. A run that read no history spaces nothing out.
pub fn waiting(
    project: Option<&LearningProject>,
    last: Option<&LearningRun>,
    runs_today: usize,
    now_ms: i64,
    forced: bool,
    empty_memory: bool,
) -> Option<&'static str> {
    if project.is_some_and(|project| project.paused) {
        return Some(PAUSED);
    }
    if runs_today >= MAX_RUNS_PER_DAY {
        return Some(DAILY_CAP);
    }
    let spacing = match last.map(|run| run.outcome.as_str()) {
        Some(PARTIAL) => BACKLOG_INTERVAL,
        _ if early(empty_memory, runs_today) => BACKLOG_INTERVAL,
        _ => MIN_INTERVAL,
    };
    let recent = last
        .filter(|run| run.outcome != SKIPPED || run.through_ms > run.from_ms)
        .is_some_and(|run| now_ms - run.started_ms < millis(spacing));
    (recent && !forced).then_some(TOO_SOON)
}

/// Whether the project at `cwd`, whose notes are in `memory`, belongs to
/// `space`, whose learner alone works on it. Blocks on storage and on git.
pub(crate) fn owns_project(
    state: &StateDir,
    cwd: &Path,
    memory: Option<&MemoryStore>,
    space: &SpaceContext,
) -> bool {
    let kept = memory
        .and_then(|memory| local_id_of_scope(memory.scope()))
        .map_or_else(|| local_project_id(cwd), str::to_owned);
    local_access(|| bound_folders(state), cwd, &kept, space) == Some(Access::Home)
}

/// What a runtime gives its learner.
pub struct LearnerDeps {
    pub state: StateDir,
    pub cwd: PathBuf,
    /// Where the user's own `AGENTS.md` lives.
    pub config_dir: Option<PathBuf>,
    /// The session's task host, which [`runner::learner_host`] narrows.
    pub host: TaskHostContext,
    pub memory: Option<Arc<MemoryStore>>,
    pub targets: Vec<LearningTarget>,
    pub spend: SpendFiler,
}

enum Wake {
    /// A turn ended: run once the session stays idle.
    Settled,
    /// A turn started: wait for it.
    Busy,
    /// Run now, whatever the spacing between runs.
    Now,
    /// Dream now, without a learner run first.
    Dream,
    Placement,
}

/// A project's learner. Dropping it stops a run in flight, which then
/// advances nothing.
pub struct Learner {
    wake: Sender<Wake>,
    project: String,
    _task: Task<()>,
}

impl Learner {
    pub fn start(deps: LearnerDeps) -> Self {
        let (wake, woken) = flume::unbounded();
        let shared = Arc::new(Shared::new(deps));
        Self {
            wake,
            project: shared.project.label.clone(),
            _task: smol::spawn(shared.run(woken)),
        }
    }

    /// A turn settled.
    pub fn nudge(&self) {
        let _ = self.wake.try_send(Wake::Settled);
    }

    /// A turn started.
    pub fn hold(&self) {
        let _ = self.wake.try_send(Wake::Busy);
    }

    /// What a frontend keeps to ask for a run.
    pub fn handle(&self) -> LearnerHandle {
        LearnerHandle {
            wake: self.wake.clone(),
            project: self.project.clone(),
        }
    }
}

/// Asks a [`Learner`] to run, while it lives.
#[derive(Clone)]
pub struct LearnerHandle {
    wake: Sender<Wake>,
    project: String,
}

impl LearnerControl for LearnerHandle {
    fn run_now(&self) -> bool {
        self.wake.try_send(Wake::Now).is_ok()
    }

    fn dream_now(&self) -> bool {
        self.wake.try_send(Wake::Dream).is_ok()
    }
}

impl LearnerHandle {
    /// The project key the learner's runs are stored under.
    pub fn project(&self) -> &str {
        &self.project
    }

    /// A handle with no learner behind it, and the probe that sees what it asked.
    #[cfg(debug_assertions)]
    pub fn detached(project: &str) -> (Self, LearnerProbe) {
        let (wake, woken) = flume::unbounded();
        let handle = Self {
            wake,
            project: project.to_owned(),
        };
        (handle, LearnerProbe(woken))
    }
}

#[cfg(debug_assertions)]
pub struct LearnerProbe(Receiver<Wake>);

#[cfg(debug_assertions)]
impl LearnerProbe {
    pub fn asked_to_run_now(&self) -> bool {
        self.0.try_iter().any(|wake| matches!(wake, Wake::Now))
    }

    pub fn asked_to_dream_now(&self) -> bool {
        self.0.try_iter().any(|wake| matches!(wake, Wake::Dream))
    }
}

#[derive(Debug, Error)]
enum LearnError {
    #[error(transparent)]
    Session(#[from] caudra_storage::sessions::SessionError),
    #[error(transparent)]
    Apply(#[from] ApplyError),
    #[error(transparent)]
    Memory(#[from] crate::memory::store::MemoryError),
}

struct Shared {
    deps: LearnerDeps,
    host: Arc<TaskHostContext>,
    project: HistoryProject,
    /// The session's own checkout, where the instruction files and skills a
    /// run writes go, so this checkout's sessions load them.
    root: PathBuf,
    /// Where runs read and check the project, from any of its checkouts.
    canonical_root: PathBuf,
    owner: String,
    /// When a dream last ran, or the dream worklist was last looked at
    /// without a learner run prompting it.
    dream_checked: Mutex<Option<Instant>>,
}

impl Shared {
    fn new(deps: LearnerDeps) -> Self {
        let canonical_root = targets::canonical_root(&deps.cwd);
        let host = Arc::new(runner::learner_host(deps.host.clone(), &canonical_root));
        Self {
            project: HistoryProject::local(&deps.cwd),
            root: targets::project_root(&deps.cwd),
            canonical_root,
            owner: OwnerId::generate().to_string(),
            dream_checked: Mutex::new(None),
            host,
            deps,
        }
    }

    /// Runs the learner, then a dream, once the session stays idle for
    /// [`IDLE_GRACE`] after a turn. While dreams catch up, the next runs as
    /// soon as no wake is waiting, and a started turn holds it until the
    /// session is idle again. The learner always gets its turn first, except
    /// when the user asks for a dream.
    async fn run(self: Arc<Self>, woken: Receiver<Wake>) {
        let mut grace = None;
        let mut catching_up = false;
        let mut busy = false;
        let mut placement_delay = Duration::ZERO;
        loop {
            let wake = match grace {
                Some(grace) => {
                    future::or(async { Some(woken.recv_async().await) }, async {
                        Timer::after(grace).await;
                        None
                    })
                    .await
                }
                None if busy || self.memory().is_none() => Some(woken.recv_async().await),
                None => Some(
                    future::or(woken.recv_async(), async {
                        Timer::after(placement_delay).await;
                        Ok(Wake::Placement)
                    })
                    .await,
                ),
            };
            let cue = match wake {
                Some(Err(_)) => return,
                Some(Ok(Wake::Settled)) => {
                    busy = false;
                    grace = Some(IDLE_GRACE);
                    continue;
                }
                Some(Ok(Wake::Busy)) => {
                    busy = true;
                    grace = None;
                    continue;
                }
                _ if !self.may_run().await => {
                    catching_up = false;
                    grace = None;
                    placement_delay = placement::POLL;
                    continue;
                }
                Some(Ok(Wake::Dream)) => DreamCue::Asked,
                Some(Ok(Wake::Placement)) => {
                    let more = self
                        .placement()
                        .await
                        .inspect_err(|error| warn!(%error,"placement review deferred"))
                        .unwrap_or(false);
                    placement_delay = if more {
                        Duration::ZERO
                    } else {
                        placement::POLL
                    };
                    continue;
                }
                Some(Ok(Wake::Now)) => self.learn_first(true, catching_up).await,
                None => self.learn_first(false, catching_up).await,
            };
            catching_up = self
                .dream(cue)
                .await
                .inspect_err(|error| warn!(project = %self.project.label, %error, "dream failed"))
                .unwrap_or(false);
            grace = catching_up.then_some(Duration::ZERO);
        }
    }

    /// Whether the session's space runs and still owns the project, which a
    /// pause or a move may have changed since the last wake.
    async fn may_run(&self) -> bool {
        let (state, cwd, memory, space) = (
            self.deps.state.clone(),
            self.deps.cwd.clone(),
            self.deps.memory.clone(),
            self.host.space.clone(),
        );
        smol::unblock(move || {
            space.check_running().is_ok() && owns_project(&state, &cwd, memory.as_deref(), &space)
        })
        .await
    }

    /// `root`, or the session's own folder while its agents may not change
    /// `root`, as when the repository around that folder is another space's.
    async fn open_root(&self, root: &Path) -> PathBuf {
        let (space, cwd, root) = (
            self.host.space.clone(),
            self.deps.cwd.clone(),
            root.to_path_buf(),
        );
        smol::unblock(move || match changeable(&space, &cwd)(&root) {
            Ok(()) => root,
            Err(_) => canonicalize_clean(&cwd),
        })
        .await
    }

    /// The history runs read and cite: the project's sessions in the
    /// learner's space.
    fn history_scope(&self) -> HistoryScope {
        HistoryScope::Project(self.project.scope.clone()).within(self.host.space.held().space())
    }

    /// Runs the learner when it is due, and says how soon a dream may follow.
    async fn learn_first(&self, forced: bool, catching_up: bool) -> DreamCue {
        let learned = self
            .attempt(forced)
            .await
            .inspect_err(|error| warn!(project = %self.project.label, %error, "continual learning run failed"))
            .unwrap_or(false);
        match learned || catching_up {
            true => DreamCue::AtOnce,
            false => DreamCue::Spaced,
        }
    }

    /// Runs the learner when it is due. True when the run changed a memory
    /// note.
    async fn attempt(&self, forced: bool) -> Result<bool, LearnError> {
        let project = self.project.label.clone();
        let now = now_ms();
        let store = self.store().await?;
        let memory = self.memory();
        let (state, last, runs_today, empty_memory) = {
            let project = project.clone();
            smol::unblock(move || {
                let state = store.project(&project)?;
                let last = store.last_run(&project, LEARN)?;
                let today = store.kind_since(&project, LEARN, now - millis(DAY))?;
                let empty = match memory {
                    Some(memory) => memory.live_count()? == 0,
                    None => false,
                };
                Ok::<_, LearnError>((state, last, today, empty))
            })
            .await?
        };
        if let Some(reason) = waiting(
            state.as_ref(),
            last.as_ref(),
            runs_today,
            now,
            forced,
            empty_memory,
        ) {
            debug!(%project, reason, "continual learning waits");
            return Ok(false);
        }
        let scope = self.history_scope();
        let first_from = now - millis(BOOTSTRAP_WINDOW);
        let from = state
            .as_ref()
            .map(|state| state.through_ms)
            .filter(|through| *through > 0)
            .unwrap_or(first_from);
        let until = now - millis(SETTLE);
        let timeline = {
            let (state, scope) = (self.deps.state.clone(), scope.clone());
            smol::unblock(move || {
                SessionDatabase::open_state(&state)?.read_caught_up(
                    &scope,
                    Instant::now() + QUERY_CATCH_UP_BUDGET,
                    |database| {
                        database.history_timeline(
                            &scope,
                            &digest::KINDS,
                            unsigned(from),
                            unsigned(until),
                            TIMELINE_LIMIT,
                        )
                    },
                )
            })
            .await
        };
        let (items, unread) = match timeline {
            Ok(Some(items)) => (items, None),
            Ok(None) => (Vec::new(), Some(INDEX_BEHIND.to_owned())),
            Err(error) => {
                warn!(%project, %error, "history could not be read before learning");
                (Vec::new(), Some(format!("{HISTORY_UNREADABLE}: {error}")))
            }
        };
        if let Some(reason) = &unread
            && !forced
        {
            debug!(%project, reason, "continual learning waits");
            return Ok(false);
        }
        let typed = digest::authored_messages(&items);
        if typed < min_user_messages(empty_memory, runs_today) && !forced {
            debug!(%project, typed, "continual learning waits for more messages");
            return Ok(false);
        }
        let store = self.store().await?;
        let begun = {
            let (project, owner) = (project.clone(), self.owner.clone());
            let cap = day_cap(now, MAX_RUNS_PER_DAY);
            smol::unblock(move || {
                store.begin(
                    &project,
                    &owner,
                    now,
                    millis(LEASE),
                    first_from,
                    LEARN,
                    Some(&cap),
                )
            })
            .await?
        };
        let Some(begun) = begun else {
            debug!(%project, "another process is learning this project, or one took the day's last run");
            return Ok(false);
        };
        let window_end = match items.len() >= TIMELINE_LIMIT {
            true => items.last().map_or(unsigned(until), |item| item.at_ms),
            false => unsigned(until),
        };
        let screened = self.screen(begun.id, digest::entries(&items)).await;
        let mut digest = Digest::pack(screened.entries, window_end);
        digest.truncated |= window_end < unsigned(until);
        let skipped = screened.skipped;
        info!(%project, run = begun.id, typed, empty_memory, items = digest.items, skipped, truncated = digest.truncated, "continual learning run started");
        let finished = match (unread, digest.items, skipped) {
            (Some(reason), ..) => FinishedRun {
                through_ms: None,
                ..idle(SKIPPED, reason, &digest, RunCounts::default())
            },
            (None, 0, 0) => idle(LEARNED, String::new(), &digest, RunCounts::default()),
            (None, 0, _) => idle(
                SKIPPED,
                NOTHING_SALIENT.to_owned(),
                &digest,
                RunCounts {
                    skipped,
                    ..RunCounts::default()
                },
            ),
            _ => self.learn(begun.id, &digest, &scope, skipped).await,
        };
        let notice = notice(begun.id, &finished);
        let store = self.store().await?;
        let (project, owner) = (project.clone(), self.owner.clone());
        let outcome = finished.outcome.clone();
        smol::unblock(move || store.finish(&project, &owner, begun.id, now_ms(), &finished))
            .await?;
        info!(project = %self.project.label, run = begun.id, outcome, "continual learning run finished");
        self.announce(begun.id, LearnerStep::Finished { outcome });
        let learned = notice.notes > 0;
        if notice.changed() {
            self.deps
                .spend
                .events
                .try_send(AgentEvent::Learned(Box::new(notice)));
        }
        Ok(learned)
    }

    /// The project's memory, when the learner may write to it.
    fn memory(&self) -> Option<Arc<MemoryStore>> {
        self.deps
            .memory
            .clone()
            .filter(|_| self.deps.targets.contains(&LearningTarget::Memory))
    }

    /// Runs the pre-screen on `entries` when it is on, and files its spend.
    async fn screen(&self, run_id: i64, entries: Vec<Entry>) -> Screened {
        let feature = DecisionFeature::LearningSalience;
        let Some(decisions) = self
            .host
            .permissions
            .decisions()
            .filter(|decisions| decisions.enabled(&feature))
        else {
            return Screened {
                entries,
                skipped: 0,
                routine: 0,
            };
        };
        let decisions = decisions.apart();
        let context = self
            .host
            .permissions
            .decision_context(json!({"learning_run": run_id}));
        let screened = screen(&decisions, &context, entries, SCREEN_TIME).await;
        self.file_decision_spend(&decisions).await;
        if *decisions.mode(&feature) == FeatureMode::Advise {
            info!(project = %self.project.label, run = run_id, would_skip = screened.routine, of = screened.entries.len(), would_skip_run = screened.routine == screened.entries.len(), "learning salience advice");
        }
        screened
    }

    async fn file_decision_spend(&self, decisions: &Decisions) {
        for ((provider, model), spent) in decisions.take_spend() {
            self.deps
                .spend
                .file(AgentEvent::ModelUsage {
                    usage: spent.usage,
                    cost: spent.cost,
                    billing: Billing::Api,
                    provider,
                    model,
                    purpose: LedgerPurpose::Decision,
                    provider_account: None,
                })
                .await;
        }
    }

    /// Runs the learner on `digest` and applies what passes. `skipped` items
    /// were left out by the pre-screen.
    async fn learn(
        &self,
        run_id: i64,
        digest: &Digest,
        scope: &HistoryScope,
        skipped: usize,
    ) -> FinishedRun {
        let files = self.files().await;
        let memory = self.memory();
        let (memory_view, collections) = match &memory {
            Some(memory) => {
                let memory = Arc::clone(memory);
                let shared = self.deps.targets.contains(&LearningTarget::Global);
                let (state, cwd, space) = (
                    self.deps.state.clone(),
                    self.deps.cwd.clone(),
                    self.host.space.clone(),
                );
                smol::unblock(move || {
                    let view = memory.view().map(|view| view.render()).ok();
                    let collections = shared.then(|| {
                        Collections::open(&state, &cwd, Some(memory), &space)
                            .own()
                            .placement(true)
                    });
                    (view, collections)
                })
                .await
            }
            None => (None, None),
        };
        let ground = self.skill_ground().await;
        let prompt = runner::prompt(&Shown {
            digest,
            memory_view,
            collections,
            files: &files,
            targets: &self.deps.targets,
            skills: ground.as_ref().map(SkillGround::section),
        });
        self.announce(
            run_id,
            LearnerStep::Started {
                prompt: prompt.clone(),
            },
        );
        let ran = future::or(
            async {
                Some(
                    runner::run::<Report>(
                        Arc::clone(&self.host),
                        &runner::LEARN,
                        run_id,
                        prompt,
                        &HashSet::new(),
                        &self.deps.spend,
                    )
                    .await,
                )
            },
            async {
                Timer::after(RUN_TIMEOUT + STOP_GRACE).await;
                None
            },
        )
        .await;
        let skipped_only = RunCounts {
            skipped,
            ..RunCounts::default()
        };
        let failed =
            |summary: String, model: String, tokens: u64, transcript: Option<String>| FinishedRun {
                outcome: FAILED.to_owned(),
                model,
                tokens,
                summary,
                dropped: "[]".to_owned(),
                counts: skipped_only.json(),
                contradicted: "[]".to_owned(),
                through_ms: None,
                edits: Vec::new(),
                transcript,
            };
        let Some(runner::Ran {
            report,
            model,
            tokens,
            transcript,
            stopped,
            ..
        }) = ran
        else {
            return failed(TIMED_OUT.to_owned(), String::new(), 0, None);
        };
        let report = match report {
            Ok(report) => report,
            Err(error) => return failed(error, model, tokens, transcript),
        };
        let (through_ms, truncated) = match stopped {
            None => (digest.through_ms, digest.truncated),
            Some(cap) => {
                let through_ms = digest.read_through(report.reviewed_through.as_deref());
                info!(project = %self.project.label, run = run_id, cap, through_ms, reviewed = report.reviewed_through.is_some(), "the learner reported after reaching its budget");
                (through_ms, true)
            }
        };
        if !self.holds_lease().await {
            return failed(LEASE_LOST.to_owned(), model, tokens, transcript);
        }
        match self
            .apply(run_id, &model, &report, files, memory, scope)
            .await
        {
            Ok(mut applied) => {
                if let Some(ground) = &ground {
                    let refused = self
                        .propose_skills(
                            run_id,
                            0,
                            &report.skills,
                            &report.skill_removals,
                            ground,
                            &applied.evidence,
                            &mut applied.applied.counts,
                        )
                        .await;
                    applied.dropped.extend(refused);
                }
                FinishedRun {
                    outcome: match (applied.applied.conflicts.is_empty(), truncated) {
                        (false, _) => CONFLICT,
                        (true, true) => PARTIAL,
                        (true, false) => LEARNED,
                    }
                    .to_owned(),
                    model,
                    tokens,
                    summary: report.summary.trim().to_owned(),
                    dropped: serde_json::to_string(&applied.dropped).unwrap_or_default(),
                    counts: RunCounts {
                        skipped,
                        ..applied.applied.counts
                    }
                    .json(),
                    contradicted: applied.contradicted,
                    through_ms: applied
                        .applied
                        .conflicts
                        .is_empty()
                        .then_some(signed(through_ms)),
                    edits: applied.applied.edits,
                    transcript,
                }
            }
            Err(error) => failed(error.to_string(), model, tokens, transcript),
        }
    }

    async fn apply(
        &self,
        run_id: i64,
        model: &str,
        report: &Report,
        files: Vec<InstructionFile>,
        memory: Option<Arc<MemoryStore>>,
        scope: &HistoryScope,
    ) -> Result<Recorded, LearnError> {
        let evidence = self.evidence(report.cited(), scope).await?;
        let (notes, shared) = {
            let memory = memory.clone();
            let (targets, state, cwd, space) = (
                self.deps.targets.clone(),
                self.deps.state.clone(),
                self.deps.cwd.clone(),
                self.host.space.clone(),
            );
            smol::unblock(move || {
                Ok::<_, LearnError>((
                    memory.as_deref().map(apply::note_names).transpose()?,
                    shared_ground(&targets, memory, &state, &cwd, &space)?,
                ))
            })
            .await?
        };
        let plan = apply::validate(report, &files, notes.as_ref(), shared.as_ref(), &evidence);
        let writes: Vec<PathBuf> = files.iter().map(|file| file.path.clone()).collect();
        let _guards = self.host.path_locks.acquire(&writes, &[]).await;
        let mut dropped = plan.dropped.clone();
        let contradicted = serde_json::to_string(&plan.contradicted).unwrap_or_default();
        let model = model.to_owned();
        let applied = smol::unblock(move || {
            apply::apply(
                &plan,
                &files,
                memory.as_deref(),
                shared.as_ref(),
                run_id,
                &model,
            )
        })
        .await?;
        dropped.extend(applied.dropped.iter().cloned());
        Ok(Recorded {
            applied,
            dropped,
            contradicted,
            evidence,
        })
    }

    /// What skill drafts are checked against, `None` when the store cannot
    /// say, which leaves skills out of the run.
    async fn skill_ground(&self) -> Option<SkillGround> {
        let store = self.store().await.ok()?;
        let project = self.project.label.clone();
        let root = self.open_root(&self.root).await;
        smol::unblock(move || SkillGround::read(&store, &project, &root))
            .await
            .inspect_err(|error| warn!(project = %self.project.label, %error, "skill drafts left out of this run"))
            .ok()
    }

    /// Proposes as operations of run `run_id` from `first_op` the skills
    /// `items` drafted that pass their checks and the `skill_candidate`
    /// screen, then the `removals` that pass theirs, for the user to accept
    /// in `/learn`. Counts them into `counts` and returns the ones it refused.
    /// A removal skips the screen: it asks whether a draft holds a procedure,
    /// which the user settled when accepting the skill.
    #[expect(clippy::too_many_arguments)]
    async fn propose_skills(
        &self,
        run_id: i64,
        first_op: usize,
        items: &[SkillItem],
        removals: &[SkillRemoval],
        ground: &SkillGround,
        evidence: &Evidence,
        counts: &mut RunCounts,
    ) -> Vec<Dropped> {
        if items.is_empty() && removals.is_empty() {
            return Vec::new();
        }
        let (drafts, mut refused) = skills::validate(items, ground, evidence);
        let (drafts, screened) = self.screen_skills(run_id, drafts).await;
        let (removed, unsupported) = skills::validate_removals(removals, &drafts, ground, evidence);
        counts.proposed += items.len() + removals.len();
        refused.extend(screened);
        refused.extend(unsupported);
        let edits: Vec<LearningEdit> = drafts
            .into_iter()
            .map(|draft| draft.edit)
            .chain(removed)
            .collect();
        if edits.is_empty() {
            return refused;
        }
        let proposals = edits.len();
        let stored = match self.store().await {
            Ok(store) => smol::unblock(move || skills::propose(&store, run_id, first_op, edits))
                .await
                .map_err(LearnError::from),
            Err(error) => Err(error),
        };
        match stored {
            Ok(()) => counts.awaiting += proposals,
            Err(error) => {
                warn!(project = %self.project.label, run = run_id, %error, "skill drafts not recorded");
                counts.failed += proposals;
            }
        }
        refused
    }

    /// Runs the `skill_candidate` screen on `drafts` when it is on, and files
    /// its spend.
    async fn screen_skills(
        &self,
        run_id: i64,
        drafts: Vec<SkillDraft>,
    ) -> (Vec<SkillDraft>, Vec<Dropped>) {
        let Some(decisions) = self
            .host
            .permissions
            .decisions()
            .filter(|decisions| decisions.enabled(&DecisionFeature::SkillCandidate))
        else {
            return (drafts, Vec::new());
        };
        let decisions = decisions.apart();
        let context = self
            .host
            .permissions
            .decision_context(json!({"learning_run": run_id}));
        let screened = skills::screen(&decisions, &context, drafts).await;
        self.file_decision_spend(&decisions).await;
        screened
    }

    /// Extends the lease for the rest of the run. False when another process
    /// took it over or the store cannot say.
    async fn holds_lease(&self) -> bool {
        let Ok(store) = self.store().await else {
            return false;
        };
        let (project, owner) = (self.project.label.clone(), self.owner.clone());
        let until = now_ms() + millis(LEASE);
        smol::unblock(move || store.renew(&project, &owner, until))
            .await
            .inspect_err(
                |error| warn!(project = %self.project.label, %error, "learning lease not renewed"),
            )
            .unwrap_or(false)
    }

    /// The cited references that name a stored item of this project.
    async fn evidence(
        &self,
        cited: HashSet<String>,
        scope: &HistoryScope,
    ) -> Result<Evidence, LearnError> {
        let cited: Vec<HistoryRef> = cited
            .iter()
            .filter_map(|cited| cited.parse().ok())
            .collect();
        let scope = scope.clone();
        let history = HistoryStore::new(self.deps.state.clone());
        let resolved = history
            .read(move |database| {
                let mut resolved = Vec::new();
                for reference in cited {
                    if database.history_item_in(&scope, &reference)? {
                        resolved.push(reference);
                    }
                }
                Ok(resolved)
            })
            .await?;
        Ok(Evidence::new(resolved))
    }

    /// The instruction files of the enabled targets, as they are now. The
    /// local file is ignored by version control before it is first written.
    /// Only General's learner writes the user's own file, while General reads
    /// what was learned there. None writes a file that its agents may not.
    async fn files(&self) -> Vec<InstructionFile> {
        let targets: Vec<LearningTarget> = self.deps.targets.clone();
        let root = self.open_root(&self.root).await;
        let (space, cwd) = (self.host.space.clone(), self.deps.cwd.clone());
        let config_dir = self.deps.config_dir.clone();
        smol::unblock(move || {
            let config_dir = config_dir.filter(|_| {
                space.held().space() == GENERAL && sees_learned_instructions(&space)
            });
            let may_change = changeable_by_agents(&space, &cwd);
            targets
                .into_iter()
                .filter_map(|target| {
                    let path = targets::target_path(target, &root, config_dir.as_deref())?;
                    may_change(&path).ok()?;
                    InstructionFile::read(target, path)
                        .map_err(|error| warn!(%error, target = target.as_str(), "instruction file unreadable"))
                        .ok()
                })
                .collect()
        })
        .await
    }

    fn announce(&self, run_id: i64, step: LearnerStep) {
        self.deps
            .spend
            .events
            .try_send(AgentEvent::LearnerActivity(Box::new(LearnerActivity {
                run_id,
                step,
            })));
    }

    async fn store(&self) -> Result<LearningStore, LearnError> {
        let state = self.deps.state.clone();
        Ok(smol::unblock(move || LearningStore::open(&state)).await?)
    }
}

/// The digest's items once the pre-screen had its say.
struct Screened {
    entries: Vec<Entry>,
    /// Items left out as routine.
    skipped: usize,
    /// Items the pre-screen judged routine, left out or not.
    routine: usize,
}

/// Scores `entries` with `decisions` in up to `time`. Enforced, it leaves
/// out the items judged routine and keeps the scores the digest packs by.
/// Otherwise every item stays and keeps its signal's priority.
async fn screen(
    decisions: &Decisions,
    context: &DecisionContext,
    mut entries: Vec<Entry>,
    time: Duration,
) -> Screened {
    score(decisions, context, &mut entries, time).await;
    let threshold = decisions.config().thresholds.routing_confidence;
    let routine = |entry: &Entry| {
        entry
            .salience
            .is_some_and(|salience| salience.routine >= threshold)
    };
    let judged_routine = entries.iter().filter(|entry| routine(entry)).count();
    if *decisions.mode(&DecisionFeature::LearningSalience) == FeatureMode::Enforce {
        entries.retain(|entry| !routine(entry));
        return Screened {
            entries,
            skipped: judged_routine,
            routine: judged_routine,
        };
    }
    for entry in &mut entries {
        entry.salience = None;
    }
    Screened {
        entries,
        skipped: 0,
        routine: judged_routine,
    }
}

/// Scores the first [`MAX_SCREENED`] of `entries` one by one, stopping once
/// `time` is spent or the engine left [`MAX_MISSES`] in a row unanswered.
/// An item without a score is never left out.
async fn score(
    decisions: &Decisions,
    context: &DecisionContext,
    entries: &mut [Entry],
    time: Duration,
) {
    let deadline = Instant::now() + time;
    let mut misses = 0;
    for entry in entries.iter_mut().take(MAX_SCREENED) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || misses >= MAX_MISSES {
            break;
        }
        let judged = future::or(decisions.learning_salience(entry, context), async {
            Timer::after(left).await;
            None
        })
        .await;
        misses = match judged {
            Some(_) => 0,
            None => misses + 1,
        };
        entry.salience = judged;
    }
}

/// What applying a report changed, with what it refused, the notes it found
/// contradicted as the run row keeps them, and the evidence it resolved.
struct Recorded {
    applied: apply::Applied,
    dropped: Vec<Dropped>,
    contradicted: String,
    evidence: Evidence,
}

/// The shared collections a run at `cwd` writes notes to: those of `space`
/// the project sees whose folder is there, when the global and memory
/// targets are both on.
fn shared_ground(
    targets: &[LearningTarget],
    memory: Option<Arc<MemoryStore>>,
    state: &StateDir,
    cwd: &Path,
    space: &SpaceContext,
) -> Result<Option<SharedGround>, MemoryError> {
    if !targets.contains(&LearningTarget::Global) || memory.is_none() {
        return Ok(None);
    }
    let stores: Vec<SharedStore> = Collections::open(state, cwd, memory, space)
        .own()
        .shared()
        .filter(|shared| shared.store.available())
        .cloned()
        .collect();
    let mut names = HashMap::new();
    for shared in &stores {
        names.insert(shared.collection.clone(), apply::note_names(&shared.store)?);
    }
    let space = space.held().space();
    Ok(Some(SharedGround {
        state: state.clone(),
        stores,
        names,
        project: session_resolver(state).project_for(cwd, space),
        space,
    }))
}

/// A run that needed no learner: the cursor moves to the digest's end.
fn idle(outcome: &str, summary: String, digest: &Digest, counts: RunCounts) -> FinishedRun {
    FinishedRun {
        outcome: outcome.to_owned(),
        model: String::new(),
        tokens: 0,
        summary,
        dropped: "[]".to_owned(),
        counts: counts.json(),
        contradicted: "[]".to_owned(),
        through_ms: Some(signed(digest.through_ms)),
        edits: Vec::new(),
        transcript: None,
    }
}

fn notice(run_id: i64, finished: &FinishedRun) -> LearnedNotice {
    let count = |target: LearningTarget| {
        finished
            .edits
            .iter()
            .filter(|edit| edit.target == target.as_str())
            .count()
    };
    LearnedNotice {
        run_id,
        summary: finished.summary.clone(),
        notes: count(LearningTarget::Memory),
        project: count(LearningTarget::Project),
        local: count(LearningTarget::Local),
        global: count(LearningTarget::Global),
    }
}

/// The cap a run of a kind allowed `of_kind` runs a day begins under.
fn day_cap(now_ms: i64, of_kind: usize) -> RunCap {
    RunCap {
        since_ms: now_ms - millis(DAY),
        runs: RUNS_PER_DAY,
        of_kind,
    }
}

fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

fn unsigned(ms: i64) -> u64 {
    u64::try_from(ms).unwrap_or_default()
}

fn signed(ms: u64) -> i64 {
    i64::try_from(ms).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use caudra_decision::{DecisionEngine, DecisionError, DecisionRequest, DecisionResponse};
    use caudra_storage::history_search::HistoryStream;
    use caudra_storage::id::{ItemId, SessionId, SpaceId};
    use caudra_storage::learning::DREAM;
    use caudra_storage::memory_collections::DEFAULT_COLLECTION;
    use caudra_storage::project_identity::{ProjectId, Target};
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::{ALL_SPACES, Access, ItemKind};
    use test_case::test_case;

    use super::*;
    use crate::agent::LOCAL_INSTRUCTION_FILE;
    use crate::agent::task_runner::ModelResolver;
    use crate::cancel::CancelMap;
    use crate::decisions::learning_salience::tests::{enforced, routine_decisions};
    use crate::history::tests::{INDEXER_LOCK_FILE, seed, seeded_text, stamped};
    use crate::hold::tests::{change, pause};
    use crate::learning::apply::CollectionItem;
    use crate::learning::digest::Signal;
    use crate::memory::collections::tests::everywhere_in;
    use crate::projects::write_marker;
    use crate::spaces::tests::Fixture;
    use crate::tools::test_support::stub_ctx_in;
    use crate::{AgentMode, Envelope, EventSender};

    const NOW_MS: i64 = 1_767_225_600_000;
    const DOCUMENT_PROJECT: &str = "learned-project";
    const OWNER: &str = "this-process";
    const ITEMS: usize = 2 * MAX_MISSES;
    const SHORT_SCREEN: Duration = Duration::from_millis(20);
    const ACTOR: &str = "test";
    const STATE_FOLDER: &str = "state";
    const PLAIN_FOLDER: &str = "plain";
    const NEW_COLLECTION: &str = "team-notes";

    /// An engine nobody can reach, counting the calls it refused.
    struct Unreachable(Arc<AtomicUsize>);

    #[async_trait]
    impl DecisionEngine for Unreachable {
        async fn decide(
            &self,
            _request: &DecisionRequest,
            _deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(DecisionError::Unreachable)
        }
    }

    /// An engine that never answers.
    struct Silent;

    #[async_trait]
    impl DecisionEngine for Silent {
        async fn decide(
            &self,
            _request: &DecisionRequest,
            _deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            future::pending().await
        }
    }

    fn entries() -> Vec<Entry> {
        (0..ITEMS)
            .map(|index| Entry {
                signal: Signal::Exchange,
                reference: HistoryRef {
                    session: SessionId::generate(),
                    stream: HistoryStream::Main,
                    item: ItemId::generate(),
                },
                session_title: String::new(),
                start_ms: index as u64,
                at_ms: index as u64,
                body: format!("user: item {index}"),
                salience: None,
            })
            .collect()
    }

    #[test]
    fn an_unreachable_engine_skips_no_history_and_is_given_up() {
        let root = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let decisions = enforced(
            &StateDir::from_path(root.path().into()),
            Unreachable(Arc::clone(&calls)),
        );

        let screened = smol::block_on(screen(
            &decisions,
            &DecisionContext::default(),
            entries(),
            SCREEN_TIME,
        ));

        assert_eq!((screened.entries.len(), screened.skipped), (ITEMS, 0));
        assert_eq!(calls.load(Ordering::SeqCst), MAX_MISSES);
    }

    #[test]
    fn a_silent_engine_skips_no_history_once_the_screen_time_is_spent() {
        let root = tempfile::tempdir().unwrap();
        let decisions = enforced(&StateDir::from_path(root.path().into()), Silent);

        let screened = smol::block_on(screen(
            &decisions,
            &DecisionContext::default(),
            entries(),
            SHORT_SCREEN,
        ));

        assert_eq!((screened.entries.len(), screened.skipped), (ITEMS, 0));
        assert!(
            screened
                .entries
                .iter()
                .all(|entry| entry.salience.is_none())
        );
    }

    fn last(outcome: &str, ago: Duration) -> LearningRun {
        LearningRun {
            id: 1,
            started_ms: NOW_MS - millis(ago),
            finished_ms: None,
            from_ms: 0,
            through_ms: 0,
            outcome: outcome.to_owned(),
            model: String::new(),
            tokens: 0,
            summary: String::new(),
            dropped: String::new(),
            counts: String::new(),
            contradicted: String::new(),
            kind: LEARN.to_owned(),
        }
    }

    #[test_case(None, 0, false, false => None ; "a_first_run")]
    #[test_case(Some((LEARNED, Duration::from_secs(60))), 1, false, false => Some(TOO_SOON) ; "right_after_a_run")]
    #[test_case(Some((LEARNED, Duration::from_secs(60))), 1, true, false => None ; "forced_right_after_a_run")]
    #[test_case(Some((LEARNED, MIN_INTERVAL)), 1, false, false => None ; "once_the_interval_passed")]
    #[test_case(Some((PARTIAL, BACKLOG_INTERVAL)), 1, false, false => None ; "a_backlog_sooner")]
    #[test_case(Some((FAILED, BACKLOG_INTERVAL)), 1, false, false => Some(TOO_SOON) ; "a_failure_waits_the_full_interval")]
    #[test_case(Some((LEARNED, MIN_INTERVAL)), MAX_RUNS_PER_DAY, true, false => Some(DAILY_CAP) ; "the_daily_cap_holds_when_forced")]
    #[test_case(Some((LEARNED, BACKLOG_INTERVAL)), 1, false, true => None ; "empty_memory_sooner")]
    #[test_case(Some((LEARNED, BACKLOG_INTERVAL)), EMPTY_MEMORY_RUNS_PER_DAY, false, true => Some(TOO_SOON) ; "empty_memory_pace_runs_out_for_the_day")]
    #[test_case(Some((LEARNED, MIN_INTERVAL)), MAX_RUNS_PER_DAY, false, true => Some(DAILY_CAP) ; "empty_memory_keeps_the_daily_cap")]
    fn when_a_learner_runs(
        previous: Option<(&str, Duration)>,
        runs_today: usize,
        forced: bool,
        empty_memory: bool,
    ) -> Option<&'static str> {
        let last = previous.map(|(outcome, ago)| last(outcome, ago));
        waiting(
            None,
            last.as_ref(),
            runs_today,
            NOW_MS,
            forced,
            empty_memory,
        )
    }

    #[test_case(0 => None ; "it_read_no_history")]
    #[test_case(1 => Some(TOO_SOON) ; "it_judged_its_history_routine")]
    fn when_a_learner_runs_after_a_skipped_run(through_ms: i64) -> Option<&'static str> {
        let skipped = LearningRun {
            through_ms,
            ..last(SKIPPED, BACKLOG_INTERVAL)
        };
        waiting(None, Some(&skipped), 0, NOW_MS, false, false)
    }

    #[test_case(false, 0 => MIN_USER_MESSAGES ; "notes_exist")]
    #[test_case(true, 0 => EMPTY_MEMORY_USER_MESSAGES ; "no_notes")]
    #[test_case(true, EMPTY_MEMORY_RUNS_PER_DAY => MIN_USER_MESSAGES ; "no_notes_after_the_early_runs")]
    fn how_many_messages_a_run_waits_for(empty_memory: bool, runs_today: usize) -> usize {
        min_user_messages(empty_memory, runs_today)
    }

    /// The learner a session of `space` starts in the fixture's folder.
    fn learner(fixture: &Fixture, space: SpaceId) -> Shared {
        learner_in(fixture, &fixture.cwd, space)
    }

    fn learner_in(fixture: &Fixture, cwd: &Path, space: SpaceId) -> Shared {
        let mut ctx = stub_ctx_in(cwd, Vec::new());
        ctx.space = fixture.context(space);
        let model: ModelResolver = Arc::new({
            let (provider, model) = (Arc::clone(&ctx.provider), Arc::clone(&ctx.model));
            move || (Arc::clone(&provider), Arc::clone(&model))
        });
        Shared::new(LearnerDeps {
            state: fixture.state.clone(),
            cwd: cwd.to_path_buf(),
            config_dir: Some(fixture.cwd.clone()),
            host: TaskHostContext::from_tool_context(
                &ctx,
                model,
                Arc::new(|| AgentMode::Build),
                Arc::new(CancelMap::new()),
            ),
            memory: None,
            targets: vec![LearningTarget::Global],
            spend: SpendFiler {
                events: EventSender::new(flume::unbounded::<Envelope>().0, 0),
                ledger: None,
            },
        })
    }

    /// Asks `learner` for a run, and says how many it has on record.
    fn runs_after_asking(learner: &Arc<Shared>) -> usize {
        let (wake, woken) = flume::unbounded();
        wake.send(Wake::Now).unwrap();
        drop(wake);
        smol::block_on(Arc::clone(learner).run(woken));
        let store = LearningStore::open(&learner.deps.state).unwrap();
        store.runs(&learner.project.label, ITEMS).unwrap().len()
    }

    #[test]
    fn paused_space_records_no_run() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let learner = Arc::new(learner(&fixture, fixture.home));

        pause(&fixture.state, fixture.home, true);
        assert_eq!(runs_after_asking(&learner), 0);
        pause(&fixture.state, fixture.home, false);
        assert_eq!(runs_after_asking(&learner), 1);
    }

    #[test]
    fn a_due_run_waits_for_the_history_index() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let learner = learner(&fixture, GENERAL);
        let routine = routine_decisions(&fixture.state);
        learner.host.permissions.set_decisions(Some(routine));
        let state = fixture.state.path();
        let base = unsigned(now_ms() - millis(MIN_INTERVAL));
        let typed: Vec<_> = (0..MIN_USER_MESSAGES)
            .map(|index| (stamped(base, index), seeded_text(ACTOR, index)))
            .collect();
        seed(state, &fixture.cwd.to_string_lossy(), &typed);
        let runs_after_a_wake = || {
            smol::block_on(learner.attempt(false)).unwrap();
            let store = LearningStore::open(&fixture.state).unwrap();
            store.runs(&learner.project.label, ITEMS).unwrap().len()
        };

        let lock = state.join(INDEXER_LOCK_FILE);
        fs::remove_file(&lock).unwrap();
        fs::create_dir(&lock).unwrap();
        assert_eq!(runs_after_a_wake(), 0);
        fs::remove_dir(&lock).unwrap();
        assert_eq!(runs_after_a_wake(), 1);
    }

    #[test_case(false; "due")]
    #[test_case(true; "asked_for")]
    fn a_damaged_session_holds_no_run_back(forced: bool) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let learner = learner(&fixture, GENERAL);
        let routine = routine_decisions(&fixture.state);
        learner.host.permissions.set_decisions(Some(routine));
        let base = unsigned(now_ms() - millis(MIN_INTERVAL));
        let typed: Vec<_> = (0..MIN_USER_MESSAGES)
            .map(|index| (stamped(base, index), seeded_text(ACTOR, index)))
            .collect();
        let folder = fixture.cwd.to_string_lossy();
        let [damaged, _] = [(); 2].map(|()| seed(fixture.state.path(), &folder, &typed));
        let database = SessionDatabase::open_state(&fixture.state).unwrap();
        database.spoil_history(damaged).unwrap();

        smol::block_on(learner.attempt(forced)).unwrap();

        let store = LearningStore::open(&fixture.state).unwrap();
        let run = store.last_run(&learner.project.label, LEARN).unwrap();
        let run = run.unwrap();
        assert_eq!(run.summary, NOTHING_SALIENT);
        assert!(run.through_ms > run.from_ms);
    }

    #[test]
    fn a_run_asked_for_is_on_record_when_the_history_cannot_be_read() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let learner = learner(&fixture, GENERAL);
        let at = unsigned(now_ms() - millis(MIN_INTERVAL));
        let folder = fixture.cwd.to_string_lossy();
        let session = seed(fixture.state.path(), &folder, &[(at, ACTOR.to_owned())]);
        let database = SessionDatabase::open_state(&fixture.state).unwrap();
        database.spoil_history_index(session).unwrap();

        smol::block_on(learner.attempt(true)).unwrap();

        let store = LearningStore::open(&fixture.state).unwrap();
        let run = store.last_run(&learner.project.label, LEARN).unwrap();
        let run = run.unwrap();
        assert_eq!(run.outcome, SKIPPED);
        assert!(
            run.summary.starts_with(HISTORY_UNREADABLE),
            "{}",
            run.summary
        );
        assert_eq!(run.through_ms, run.from_ms);
    }

    #[test]
    fn moved_project_records_no_run() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let learner = Arc::new(learner(&fixture, fixture.home));
        let project = fixture.project.to_string();
        let database = SessionDatabase::open_state(&fixture.state).unwrap();
        let moved = database
            .spaces()
            .set_home(ItemKind::Project, &project, fixture.other, ACTOR);
        moved.unwrap();

        assert_eq!(runs_after_asking(&learner), 0);
    }

    #[test]
    fn only_general_writes_the_global_block_while_it_reads_it() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let written = |space| smol::block_on(learner(&fixture, space).files()).len();
        assert_eq!([GENERAL, fixture.home].map(written), [1, 0]);

        let database = SessionDatabase::open_state(&fixture.state).unwrap();
        let moved =
            database
                .spaces()
                .set_home(ItemKind::Memory, DEFAULT_COLLECTION, fixture.home, ACTOR);
        moved.unwrap();

        assert_eq!([GENERAL, fixture.home].map(written), [0, 0]);
    }

    /// How many files the learner writes that works in a project of its space,
    /// and the one of General in a folder without a project.
    #[test_case(false => [2, 3]; "anywhere")]
    #[test_case(true => [2, 0]; "only_in_projects")]
    fn a_learner_writes_where_its_agents_change_files(limited: bool) -> [usize; 2] {
        let fixture = Fixture::new(DecidedBy::Operator);
        let plain = fixture.cwd.with_file_name(PLAIN_FOLDER);
        fs::create_dir(&plain).unwrap();
        change(&fixture.state, ALL_SPACES, |space| {
            space.limits.changes_only_in_projects = limited;
        });
        [(&fixture.cwd, fixture.home), (&plain, GENERAL)].map(|(cwd, space)| {
            let mut learner = learner_in(&fixture, cwd, space);
            learner.deps.targets = vec![
                LearningTarget::Project,
                LearningTarget::Local,
                LearningTarget::Global,
            ];
            smol::block_on(learner.files()).len()
        })
    }

    #[cfg(unix)]
    #[test]
    fn a_learner_leaves_a_link_into_another_space_alone() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let theirs = fixture.others_inside().join(LOCAL_INSTRUCTION_FILE);
        fs::write(&theirs, "").unwrap();
        symlink(&theirs, fixture.cwd.join(LOCAL_INSTRUCTION_FILE)).unwrap();
        let mut learner = learner(&fixture, fixture.home);
        learner.deps.targets = vec![LearningTarget::Local];

        assert_eq!(smol::block_on(learner.files()), []);
    }

    #[test]
    fn a_learner_writes_to_the_repository_around_its_folder_only_while_it_may() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let cwd = fixture.others_inside();
        fs::create_dir(fixture.cwd.join(".git")).unwrap();
        let mut learner = learner_in(&fixture, &cwd, fixture.other);
        learner.deps.targets = vec![LearningTarget::Local];
        let written = |access| {
            fixture.share(ItemKind::Project, &fixture.project.to_string(), access);
            smol::block_on(learner.files()).remove(0).path
        };
        let [own, around] =
            [&cwd, &fixture.cwd].map(|root| canonicalize_clean(root).join(LOCAL_INSTRUCTION_FILE));

        assert_eq!(written(Some(Access::Use)), around);
        assert_eq!(written(Some(Access::Read)), own);
        assert_eq!(written(None), own);
    }

    /// Where a test run's project notes live.
    enum Notes {
        Off,
        Local,
    }

    #[test_case(Notes::Local, &[LearningTarget::Memory, LearningTarget::Global] => Some(vec![DEFAULT_COLLECTION.to_owned()]) ; "local_memory_and_both_targets")]
    #[test_case(Notes::Local, &[LearningTarget::Memory] => None ; "the_global_target_off")]
    #[test_case(Notes::Off, &[LearningTarget::Global] => None ; "the_memory_target_off")]
    fn shared_notes_go_to_visible_collections_only_beside_local_memory(
        notes: Notes,
        targets: &[LearningTarget],
    ) -> Option<Vec<String>> {
        let root = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(root.path().join("state"));
        let memory = match notes {
            Notes::Off => None,
            Notes::Local => Some(MemoryStore::for_cwd(&state, root.path()).unwrap()),
        };

        let space = SpaceContext::detached();
        let ground = shared_ground(targets, memory, &state, root.path(), &space).unwrap()?;

        assert!(ground.project.is_none());
        Some(
            ground
                .stores
                .iter()
                .map(|shared| shared.collection.to_string())
                .collect(),
        )
    }

    #[test]
    fn a_learner_writes_to_no_collection_its_space_borrows() {
        let fixture = Fixture::new(DecidedBy::Operator);
        everywhere_in(&fixture.state, NEW_COLLECTION, fixture.home);
        fixture.share(ItemKind::Memory, NEW_COLLECTION, Some(Access::Use));
        let written = |space| {
            let targets = [LearningTarget::Memory, LearningTarget::Global];
            let memory = MemoryStore::for_cwd(&fixture.state, &fixture.cwd).ok();
            let space = fixture.context(space);
            let ground = shared_ground(&targets, memory, &fixture.state, &fixture.cwd, &space);
            ground.unwrap().unwrap().stores.len()
        };

        assert_eq!([fixture.home, fixture.other].map(written), [1, 0]);
    }

    #[test]
    fn a_new_collection_targets_the_project_the_run_folder_resolves_to() {
        crate::engine::run_in_process();
        let root = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(root.path().join(STATE_FOLDER));
        let project = ProjectId::generate();
        write_marker(root.path(), project, false).unwrap();
        let memory = MemoryStore::for_cwd(&state, root.path()).unwrap();
        let item = CollectionItem {
            name: NEW_COLLECTION.to_owned(),
            description: NEW_COLLECTION.to_owned(),
            belongs: NEW_COLLECTION.to_owned(),
            excludes: String::new(),
            sensitive: false,
            everywhere: false,
        };

        let ground = shared_ground(
            &[LearningTarget::Memory, LearningTarget::Global],
            Some(memory),
            &state,
            root.path(),
            &SpaceContext::detached(),
        )
        .unwrap()
        .unwrap();
        let planned = apply::new_collection(&item, ground.project.as_ref()).unwrap();

        assert_eq!(
            planned.draft.targets,
            [Target {
                project,
                subpath: None,
            }]
        );
    }

    #[test]
    fn a_day_of_dreams_leaves_the_learner_its_runs() {
        let root = tempfile::tempdir().unwrap();
        let store = LearningStore::open(&StateDir::from_path(root.path().into())).unwrap();
        let begin = |kind: &str, of_kind: usize| {
            store
                .begin(
                    DOCUMENT_PROJECT,
                    OWNER,
                    NOW_MS,
                    millis(LEASE),
                    NOW_MS,
                    kind,
                    Some(&day_cap(NOW_MS, of_kind)),
                )
                .unwrap()
        };
        let finished = FinishedRun {
            outcome: LEARNED.to_owned(),
            model: String::new(),
            tokens: 0,
            summary: String::new(),
            dropped: "[]".to_owned(),
            counts: RunCounts::default().json(),
            contradicted: "[]".to_owned(),
            through_ms: None,
            edits: Vec::new(),
            transcript: None,
        };
        for _ in 0..MAX_DREAMS_PER_DAY {
            let dream = begin(DREAM, MAX_DREAMS_PER_DAY).unwrap();
            store
                .finish(DOCUMENT_PROJECT, OWNER, dream.id, NOW_MS, &finished)
                .unwrap();
        }

        assert_eq!(begin(DREAM, MAX_DREAMS_PER_DAY), None);
        assert!(begin(LEARN, MAX_RUNS_PER_DAY).is_some());
    }

    #[test]
    fn a_paused_project_waits_even_when_forced() {
        let paused = LearningProject {
            paused: true,
            ..LearningProject::default()
        };
        assert_eq!(
            waiting(Some(&paused), None, 0, NOW_MS, true, true),
            Some(PAUSED)
        );
    }
}
