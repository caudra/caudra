//! When a dream runs, and the run itself. A project looks for a dream after a
//! learner run that changed memory, when the user asks, and otherwise at most
//! every [`MIN_INTERVAL`]. While the worklist holds more notes than one dream
//! rereads, dreams follow each other until it is empty, a dream fails, is
//! deferred, rereads nothing or cannot record what it reread, or the day's
//! dreams are spent. A deferred dream holds the next one off for
//! [`DEFERRED_BACKOFF`] unless the user asks. An empty worklist makes no run
//! and no model call unless the index
//! alone is due, at most once a day. Asked for, it records a run that made no
//! model call.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::iter;
use std::sync::{Arc, MutexGuard};
use std::time::{Duration, Instant};

use caudra_config::decisions::FeatureMode;
use caudra_storage::history_search::{HistoryKind, HistoryQuery, HistorySort};
use caudra_storage::learning::{DREAM, FinishedRun, LearningRun};
use caudra_storage::memory_journal::body_hash;
use futures_lite::future;
use serde_json::json;
use smol::Timer;
use tracing::{debug, info, warn};

use super::{
    BOOTSTRAP_WINDOW, CONFLICT, DAY, DEFERRED, FAILED, LEARNED, LEASE, LEASE_LOST, LearnError,
    MIN_INTERVAL, PAUSED, SKIPPED, STOP_GRACE, Shared, TIMED_OUT, day_cap, millis,
};
use crate::decisions::memory_dream::{Bearing, NoteText, Relation};
use crate::decisions::{DecisionFeature, Decisions};
use crate::history::HistoryStore;
use crate::learning::apply::{Contradiction, Dropped, RunCounts};
use crate::learning::dream::anchors::{self, Anchors};
use crate::learning::dream::index::IndexGround;
use crate::learning::dream::report::{self, DreamReport};
use crate::learning::dream::worklist::{self, Candidate, Inputs, Note, Source};
use crate::learning::dream::{
    self, COLLECTION_DREAM_EVERY_MS, Cluster, Dreamer, Place, Reach, ShownNote,
};
use crate::learning::problem;
use crate::learning::runner::{self, RUN_TIMEOUT, Tally};
use crate::learning::{LearnedNotice, LearnerStep};
use crate::memory::collections::Collections;
use crate::memory::search::{name_words, significant_words};
use crate::memory::store::{MemoryError, MemoryStore, now_ms};
use crate::memory::tree::VIEW;
use crate::types::AgentEvent;

/// Dreams one project may run a day, however far behind its worklist is.
pub const MAX_DREAMS_PER_DAY: usize = 128;
/// How long after a deferred dream the next may start, unless the user asks
/// for one, so a history that cannot be read is not hammered.
pub const DEFERRED_BACKOFF: Duration = Duration::from_secs(15 * 60);
/// How far back a dream looks for the learner runs that contradicted notes.
const FIRST_LOOKBACK: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// Notes read since the last dream that the still-true check asks about.
const MAX_STILL_TRUE: usize = 6;
/// Volatile candidates the volatility check asks about, oldest first.
const MAX_VOLATILITY: usize = 12;
/// What a dream files a question it could not settle under.
const UNRESOLVED: &str = "unresolved";
const DREAMS_SPENT: &str = "the day's dreams are spent";
const BACKING_OFF: &str = "the last dream was deferred";
pub const NOTHING_TO_DREAM: &str = "the worklist is empty";
/// Only what a person said bears on whether a note still holds: a tool result
/// may hold text fetched from anywhere.
const HISTORY_KINDS: [HistoryKind; 1] = [HistoryKind::User];

/// What a dream reads before it decides to run.
struct Ground {
    reach: Reach,
    notes: Vec<Note>,
    contradicted: HashMap<String, String>,
    held: HashSet<String>,
    last_dream: Option<LearningRun>,
    /// When the project's first dream started.
    dreams_began: Option<i64>,
    /// The project's index, when its view folds at `index_room`.
    index: Option<IndexGround>,
    /// The bytes of the view the project's lines get.
    index_room: usize,
}

/// What prompts the pump to look for a dream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum DreamCue {
    /// Only once [`MIN_INTERVAL`] passed since the last look.
    Spaced,
    /// The learner run before changed memory, or the dream before left notes
    /// on the worklist.
    AtOnce,
    /// The user asked. An empty worklist still records a run, so `/learn`
    /// shows the answer.
    Asked,
}

impl Shared {
    /// Dreams when one is due and the worklist has notes on it. True when the
    /// next dream should follow right away.
    pub(super) async fn dream(&self, cue: DreamCue) -> Result<bool, LearnError> {
        let Some(memory) = self.memory() else {
            return Ok(false);
        };
        if cue == DreamCue::Spaced && !self.dream_check_due() {
            return Ok(false);
        }
        let project = self.project.label.clone();
        let now = now_ms();
        let store = self.store().await?;
        let (state, dreams_today, last_dream, dreams_began, contradicted) = {
            let project = project.clone();
            smol::unblock(move || {
                Ok::<_, LearnError>((
                    store.project(&project)?,
                    store.kind_since(&project, DREAM, now - millis(DAY))?,
                    store.last_run(&project, DREAM)?,
                    store.first_started(&project, DREAM)?,
                    store.contradicted_since(&project, now - millis(FIRST_LOOKBACK))?,
                ))
            })
            .await?
        };
        let waiting = match () {
            _ if state.is_some_and(|state| state.paused) => Some(PAUSED),
            _ if dreams_today >= MAX_DREAMS_PER_DAY => Some(DREAMS_SPENT),
            _ if cue != DreamCue::Asked && backing_off(last_dream.as_ref(), now) => {
                Some(BACKING_OFF)
            }
            _ => None,
        };
        if let Some(reason) = waiting {
            debug!(%project, reason, "dream waits");
            return Ok(false);
        }
        let ground = {
            let (state, cwd, space, index, no_global_memory) = (
                self.deps.state.clone(),
                self.deps.cwd.clone(),
                self.host.space.clone(),
                self.deps.host.config.memory.index,
                self.deps.host.config.no_global_memory,
            );
            smol::unblock(move || {
                let index_room = match no_global_memory {
                    true => VIEW,
                    false => Collections::open(&state, &cwd, Some(Arc::clone(&memory)), &space)
                        .own()
                        .local_room(),
                };
                let reach = dream::reach(memory, &state, &cwd, &space, no_global_memory, now);
                let notes = worklist::notes(&reach.places)?;
                let index = index
                    .then(|| index_ground(&reach.places, &notes, index_room))
                    .flatten();
                let mut held = HashSet::new();
                for (place, store) in &reach.places {
                    let claimed = store
                        .journal()
                        .claimed(store.scope(), 0, now)
                        .map_err(MemoryError::from)?;
                    held.extend(claimed.iter().map(|name| place.address(name)));
                }
                Ok::<_, LearnError>(Ground {
                    contradicted: contradicted_notes(&contradicted, &notes),
                    reach,
                    notes,
                    held,
                    last_dream,
                    dreams_began,
                    index,
                    index_room,
                })
            })
            .await?
        };
        self.pick_and_dream(ground, cue).await
    }

    /// Whether enough time passed since a dream last ran or the worklist was
    /// last looked at without a learner run to prompt it, and marks it
    /// looked at.
    fn dream_check_due(&self) -> bool {
        let mut checked = self.dream_checked();
        let due = checked.is_none_or(|at| at.elapsed() >= MIN_INTERVAL);
        if due {
            *checked = Some(Instant::now());
        }
        due
    }

    fn dream_checked(&self) -> MutexGuard<'_, Option<Instant>> {
        self.dream_checked
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    async fn pick_and_dream(&self, mut ground: Ground, cue: DreamCue) -> Result<bool, LearnError> {
        let project = self.project.label.clone();
        let decisions = self.dream_decisions();
        let since = ground.last_dream.as_ref().map(|run| run.started_ms);
        if let Some(decisions) = &decisions {
            self.still_true(decisions, &mut ground, since).await;
        }
        let root = self.open_root(&self.canonical_root).await;
        let (candidates, ground) = smol::unblock(move || {
            let anchors = Anchors::new(&root);
            let candidates = worklist::candidates(&Inputs {
                notes: &ground.notes,
                contradicted: &ground.contradicted,
                held: &ground.held,
                new_since: ground.dreams_began,
                now_ms: now_ms(),
                anchors: Some(&anchors),
            });
            (candidates, ground)
        })
        .await;
        let candidates = match &decisions {
            Some(decisions) => self.judge_volatile(decisions, candidates, &ground).await,
            None => candidates,
        };
        let mut picked = self
            .with_code_facts(worklist::pick(&candidates, &ground.held), &ground.notes)
            .await;
        if let Some(decisions) = &decisions {
            self.relate(decisions, &mut picked, &ground).await;
            self.file_decision_spend(decisions).await;
        }
        let now = now_ms();
        let index_due = index_alone_due(ground.index.as_ref(), since, now);
        let empty = picked.is_empty() && !index_due;
        match (empty, cue) {
            (true, DreamCue::Asked) => {
                info!(%project, notes = ground.notes.len(), "dream asked for with an empty worklist");
            }
            (true, _) => {
                debug!(%project, notes = ground.notes.len(), "dream worklist empty");
                return Ok(false);
            }
            (false, _) => {}
        }
        let left = candidates.len() > picked.len();
        let store = self.store().await?;
        let begun = {
            let (project, owner) = (project.clone(), self.owner.clone());
            let first_from = now - millis(BOOTSTRAP_WINDOW);
            let cap = day_cap(now, MAX_DREAMS_PER_DAY);
            smol::unblock(move || {
                store.begin(
                    &project,
                    &owner,
                    now,
                    millis(LEASE),
                    first_from,
                    DREAM,
                    Some(&cap),
                )
            })
            .await?
        };
        let Some(begun) = begun else {
            debug!(%project, "another process is learning this project, or one took the day's last run");
            return Ok(false);
        };
        let sources: Vec<&str> = picked.iter().map(|picked| picked.source.as_str()).collect();
        info!(%project, run = begun.id, notes = picked.len(), ?sources, "dream started");
        let claimed = match empty {
            true => Ok(HashMap::new()),
            false => match enter(&ground, &picked, begun.id).await {
                Ok(()) => claim(&ground.reach.places, &picked, begun.id, now).await,
                Err(error) => Err(error),
            },
        };
        let (notes_shown, ran) = match claimed {
            Ok(shown) if !shown.is_empty() || index_due => {
                let index = self.shown_index(&ground, &shown).await;
                let notes_shown = shown.len();
                let ran = self
                    .dream_run(begun.id, &picked, shown, &ground, index.as_ref())
                    .await;
                (notes_shown, ran)
            }
            Ok(_) if empty => (0, DreamRan::ended(idle_dream(NOTHING_TO_DREAM))),
            Ok(_) => (0, DreamRan::ended(idle_dream(""))),
            Err(error) => (
                0,
                DreamRan::ended(failed_dream(error.to_string(), String::new(), 0, None)),
            ),
        };
        let DreamRan {
            finished,
            rested,
            tally,
            stopped,
        } = ran;
        *self.dream_checked() = Some(Instant::now());
        let more = rested && catches_up(&finished.outcome, notes_shown, left);
        let places = ground.reach.places.clone();
        let released = smol::unblock(move || {
            places
                .iter()
                .try_for_each(|(_, store)| store.journal().release_claims(begun.id))
        })
        .await;
        if let Err(error) = released {
            debug!(%project, %error, "dream claims not released; they lapse with the lease");
        }
        let applied: usize = serde_json::from_str::<serde_json::Value>(&finished.counts)
            .ok()
            .and_then(|counts| counts.get("applied")?.as_u64())
            .and_then(|applied| usize::try_from(applied).ok())
            .unwrap_or_default();
        let summary = finished.summary.clone();
        let outcome = finished.outcome.clone();
        let store = self.store().await?;
        let (project_key, owner) = (project.clone(), self.owner.clone());
        smol::unblock(move || store.finish(&project_key, &owner, begun.id, now_ms(), &finished))
            .await?;
        info!(
            %project,
            run = begun.id,
            outcome,
            applied,
            notes_shown,
            more,
            fresh_tokens = tally.fresh_tokens,
            tool_calls = tally.calls,
            history_calls = tally.host_calls,
            history_lookups = tally.history_lookups,
            history_errors = tally.history_errors,
            file_reads = tally.file_reads,
            refused_calls = tally.refused,
            stopped,
            "dream finished"
        );
        self.announce(begun.id, LearnerStep::Finished { outcome });
        if applied > 0 {
            self.deps
                .spend
                .events
                .try_send(AgentEvent::Learned(Box::new(LearnedNotice {
                    run_id: begun.id,
                    summary,
                    notes: applied,
                    project: 0,
                    local: 0,
                    global: 0,
                })));
        }
        Ok(more)
    }

    /// The file references `report` cites that
    /// [`citable`](anchors::citable) admits.
    async fn cited_files(&self, report: &DreamReport) -> HashSet<String> {
        let cited: Vec<String> = report
            .cited()
            .into_iter()
            .filter(|reference| report::file_reference(reference).is_some())
            .collect();
        if cited.is_empty() {
            return HashSet::new();
        }
        let root = self.open_root(&self.canonical_root).await;
        smol::unblock(move || {
            let paths: Vec<&str> = cited
                .iter()
                .filter_map(|reference| report::file_reference(reference))
                .collect();
            let citable = anchors::citable(&root, &paths);
            cited
                .iter()
                .filter(|reference| {
                    report::file_reference(reference).is_some_and(|path| citable.contains(path))
                })
                .cloned()
                .collect()
        })
        .await
    }

    /// `picked` with what the project's tracked files say of the code each
    /// note whose check failed names.
    async fn with_code_facts(&self, mut picked: Vec<Candidate>, notes: &[Note]) -> Vec<Candidate> {
        let bodies: HashMap<String, String> = notes
            .iter()
            .map(|note| (note.address(), note))
            .filter(|(address, _)| {
                picked.iter().any(|candidate| {
                    candidate.source == Source::FailedCheck && candidate.address == *address
                })
            })
            .map(|(address, note)| (address, note.entry.body.clone()))
            .collect();
        if bodies.is_empty() {
            return picked;
        }
        let root = self.open_root(&self.canonical_root).await;
        smol::unblock(move || {
            worklist::add_code_facts(&mut picked, &bodies, &root);
            picked
        })
        .await
    }

    /// The project's index as the dream is shown it, read again now that
    /// the run entered the project, so a note forgotten since the ground was
    /// read never reaches the prompt. `None` when the index is off, the view
    /// does not fold, or the dream was shown a collection's notes, whose
    /// text must never reach the project's index.
    async fn shown_index(
        &self,
        ground: &Ground,
        shown: &HashMap<String, ShownNote>,
    ) -> Option<IndexGround> {
        if ground.index.is_none() || shown.values().any(|note| note.place != Place::Project) {
            return None;
        }
        let project: Vec<(Place, Arc<MemoryStore>)> = ground
            .reach
            .places
            .iter()
            .filter(|(place, _)| *place == Place::Project)
            .cloned()
            .collect();
        let room = ground.index_room;
        smol::unblock(move || {
            let notes = worklist::notes(&project)
                .inspect_err(|error| warn!(%error, "memory index notes unreadable"))
                .ok()?;
            index_ground(&project, &notes, room)
        })
        .await
    }

    /// Runs the dream, and says whether the notes it reread now rest, which
    /// a dream that changed nothing needs to leave the worklist.
    async fn dream_run(
        &self,
        run_id: i64,
        picked: &[Candidate],
        shown: HashMap<String, ShownNote>,
        ground: &Ground,
        index: Option<&IndexGround>,
    ) -> DreamRan {
        let nonce = dream::prompt::nonce();
        let mut prompt = dream::prompt::prompt(picked, &shown, &ground.reach.catalog, &nonce);
        if let Some(index) = index {
            prompt.push_str(&index.section(&nonce));
        }
        let skill_ground = self.skill_ground().await;
        if let Some(skill_ground) = &skill_ground {
            prompt.push_str(&skill_ground.section());
        }
        self.announce(
            run_id,
            LearnerStep::Started {
                prompt: prompt.clone(),
            },
        );
        let look_up: HashSet<String> = picked
            .iter()
            .filter(|candidate| matches!(candidate.source, Source::Volatile | Source::New))
            .filter(|candidate| shown.contains_key(&candidate.address))
            .map(|candidate| candidate.address.clone())
            .collect();
        let ran = future::or(
            async {
                Some(
                    runner::run::<DreamReport>(
                        Arc::clone(&self.host),
                        &runner::DREAM,
                        run_id,
                        prompt,
                        &look_up,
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
        let Some(runner::Ran {
            report,
            model,
            tokens,
            transcript,
            stopped,
            tally,
        }) = ran
        else {
            return DreamRan::ended(failed_dream(TIMED_OUT.to_owned(), String::new(), 0, None));
        };
        let failed = |summary: String, model: String, transcript: Option<String>| DreamRan {
            finished: failed_dream(summary, model, tokens, transcript),
            rested: false,
            tally,
            stopped,
        };
        let report = match report {
            Ok(report) => report,
            Err(error) => return failed(error, model, transcript),
        };
        if !self.holds_lease().await {
            return failed(LEASE_LOST.to_owned(), model, transcript);
        }
        let evidence = match self.evidence(report.cited(), &self.history_scope()).await {
            Ok(evidence) => evidence,
            Err(error) => return failed(error.to_string(), model, transcript),
        };
        let files = self.cited_files(&report).await;
        let exists: HashSet<String> = ground.notes.iter().map(Note::address).collect();
        let mut plan = report::validate(
            &report,
            &shown,
            &exists,
            &evidence,
            &files,
            &ground.reach.collections,
        );
        let (index, index_dropped) = dream::index::validate(&report, index);
        plan.index = index;
        let mut stores: HashMap<Place, Arc<MemoryStore>> = ground
            .reach
            .places
            .iter()
            .chain(&ground.reach.others)
            .cloned()
            .collect();
        let mut dropped = plan.dropped.clone();
        dropped.extend(index_dropped);
        dropped.extend(report.unresolved.iter().map(|unresolved| Dropped {
            target: UNRESOLVED.to_owned(),
            item: unresolved.name.clone(),
            reason: unresolved.reason.clone(),
        }));
        let first_skill_op = plan.ops.len();
        let deferred = tally.history_errors > 0 && !report.unresolved.is_empty();
        let reread = match deferred {
            true => without_unresolved(shown, &report),
            false => shown,
        };
        let (mut counts, moved, rested) = {
            let (model, owner, state, space) = (
                model.clone(),
                self.owner.clone(),
                self.deps.state.clone(),
                self.host.space.held().space(),
            );
            smol::unblock(move || {
                let dreamer = Dreamer {
                    run_id,
                    owner: &owner,
                    model: &model,
                    state: &state,
                    space,
                };
                let (mut counts, mut moved) = dream::apply(&plan, &mut stores, &dreamer);
                if let Some(index) = &plan.index {
                    moved.extend(dream::apply_index(index, &stores, &dreamer, &mut counts));
                }
                let rested = dream::mark_dreamed(&reread, &stores, run_id, now_ms());
                (counts, moved, rested)
            })
            .await
        };
        dropped.extend(moved);
        if let Some(skill_ground) = &skill_ground {
            let refused = self
                .propose_skills(
                    run_id,
                    first_skill_op,
                    &report.skills,
                    &report.skill_removals,
                    skill_ground,
                    &evidence,
                    &mut counts,
                )
                .await;
            dropped.extend(refused);
        }
        let finished = FinishedRun {
            outcome: match (deferred, counts.conflicted + counts.failed) {
                (true, _) => DEFERRED,
                (false, 0) => LEARNED,
                (false, _) => CONFLICT,
            }
            .to_owned(),
            model,
            tokens,
            summary: report.summary.trim().to_owned(),
            dropped: serde_json::to_string(&dropped).unwrap_or_default(),
            counts: counts.json(),
            contradicted: "[]".to_owned(),
            through_ms: None,
            edits: Vec::new(),
            transcript,
        };
        DreamRan {
            finished,
            rested,
            tally,
            stopped,
        }
    }

    /// The decision service apart from the session's, when any dream
    /// feature is on.
    fn dream_decisions(&self) -> Option<Decisions> {
        let decisions = self.host.permissions.decisions()?;
        [
            DecisionFeature::MemoryVolatility,
            DecisionFeature::MemoryStillTrue,
            DecisionFeature::MemoryDuplicates,
        ]
        .iter()
        .any(|feature| decisions.enabled(feature))
        .then(|| decisions.apart())
    }

    /// Asks whether the newest history about each note read since the last
    /// dream contradicts it, and files the contradicted ones when enforced.
    async fn still_true(&self, decisions: &Decisions, ground: &mut Ground, since: Option<i64>) {
        let feature = DecisionFeature::MemoryStillTrue;
        if !decisions.enabled(&feature) {
            return;
        }
        let since = since.unwrap_or(now_ms() - millis(FIRST_LOOKBACK));
        let mut read: Vec<&Note> = ground
            .notes
            .iter()
            .filter(|note| note.access.last_read_ms.is_some_and(|read| read > since))
            .filter(|note| !ground.contradicted.contains_key(&note.address()))
            .collect();
        read.sort_by_key(|note| Reverse(note.access.last_read_ms));
        read.truncate(MAX_STILL_TRUE);
        let context = self
            .host
            .permissions
            .decision_context(json!({"dream": self.project.label}));
        let scope = self.history_scope();
        let history = HistoryStore::new(self.deps.state.clone());
        let mut found = Vec::new();
        for note in read {
            let mut query = HistoryQuery::new(query_text(note), scope.clone());
            query.kinds = Some(HISTORY_KINDS.to_vec());
            query.since_ms = u64::try_from(note.entry.meta.created_ms).ok();
            query.sort = HistorySort::Newest;
            query.limit = 1;
            let Ok(page) = history
                .read(move |database| database.search_history(&query))
                .await
            else {
                continue;
            };
            let Some(hit) = page.hits.into_iter().next() else {
                continue;
            };
            let bearing = decisions
                .memory_still_true(note_text(note), &hit.snippet.text, &context)
                .await;
            debug!(project = %self.project.label, note = %note.address(), reference = %hit.reference, ?bearing, "dream still-true check");
            if bearing == Some(Bearing::Contradicts) {
                found.push((note.address(), hit.reference.to_string()));
            }
        }
        if *decisions.mode(&feature) == FeatureMode::Enforce {
            ground
                .contradicted
                .extend(found.into_iter().map(|(address, reference)| {
                    (address, format!("history item {reference} contradicts it"))
                }));
        }
    }

    /// Asks whether each of the oldest volatile candidates really goes stale
    /// on its own, and drops those judged stable when enforced.
    async fn judge_volatile(
        &self,
        decisions: &Decisions,
        candidates: Vec<Candidate>,
        ground: &Ground,
    ) -> Vec<Candidate> {
        let feature = DecisionFeature::MemoryVolatility;
        if !decisions.enabled(&feature) {
            return candidates;
        }
        let context = self
            .host
            .permissions
            .decision_context(json!({"dream": self.project.label}));
        let stable_below = 1.0 - decisions.config().thresholds.routing_confidence;
        let notes: HashMap<String, &Note> = ground
            .notes
            .iter()
            .map(|note| (note.address(), note))
            .collect();
        let places = ground.reach.places.clone();
        let known = smol::unblock(move || stable_versions(&places)).await;
        let mut stable = HashSet::new();
        let mut judged_now: Vec<&Note> = Vec::new();
        let volatile = candidates
            .iter()
            .filter(|candidate| candidate.source == Source::Volatile)
            .filter_map(|candidate| notes.get(&candidate.address));
        for note in volatile {
            let hash = body_hash(&note.entry.body);
            if known.get(&note.address()) == Some(&hash) {
                stable.insert(note.address());
                continue;
            }
            if judged_now.len() == MAX_VOLATILITY {
                continue;
            }
            let judged = decisions.memory_volatility(note_text(note), &context).await;
            if judged.is_some_and(|volatility| volatility <= stable_below) {
                stable.insert(note.address());
                judged_now.push(note);
            }
        }
        info!(project = %self.project.label, judged_stable = stable.len(), newly = judged_now.len(), "dream volatility check");
        let places = ground.reach.places.clone();
        let fresh: Vec<(Place, String, [u8; 32])> = judged_now
            .iter()
            .map(|note| {
                let hash = body_hash(&note.entry.body);
                (note.place.clone(), note.entry.meta.name.clone(), hash)
            })
            .collect();
        smol::unblock(move || mark_stable(&places, &fresh)).await;
        match *decisions.mode(&feature) {
            FeatureMode::Enforce => candidates
                .into_iter()
                .filter(|candidate| !stable.contains(&candidate.address))
                .collect(),
            _ => candidates,
        }
    }

    /// Notes for the dreamer how the engine relates each duplicate to the
    /// notes beside it.
    async fn relate(&self, decisions: &Decisions, picked: &mut [Candidate], ground: &Ground) {
        if !decisions.enabled(&DecisionFeature::MemoryDuplicates) {
            return;
        }
        let context = self
            .host
            .permissions
            .decision_context(json!({"dream": self.project.label}));
        let notes: HashMap<String, &Note> = ground
            .notes
            .iter()
            .map(|note| (note.address(), note))
            .collect();
        for candidate in picked
            .iter_mut()
            .filter(|candidate| candidate.source == Source::Duplicate)
        {
            let Some(older) = notes.get(&candidate.address) else {
                continue;
            };
            let mut judged = Vec::new();
            for address in &candidate.beside {
                let Some(newer) = notes.get(address) else {
                    continue;
                };
                if let Some(relation) = decisions
                    .memory_relation(note_text(older), note_text(newer), &context)
                    .await
                {
                    candidate
                        .judged
                        .insert(address.clone(), mergeable(relation, older, newer));
                    judged.push(format!("`{address}` {}", relation.as_str()));
                }
            }
            if !judged.is_empty() {
                candidate.detail = format!("a quick judgement found {}", judged.join(", "));
            }
        }
    }
}

/// Whether a note judged `relation` to `older` may merge with it: a
/// duplicate or a newer version may, and so may one problem record that
/// refines another, whose attempts then share one note.
fn mergeable(relation: Relation, older: &Note, newer: &Note) -> bool {
    match relation {
        Relation::Duplicate | Relation::Supersedes => true,
        Relation::Refines => [older, newer]
            .iter()
            .all(|note| problem::is_problem(&note.entry.body)),
        Relation::Unrelated => false,
    }
}

/// Whether the next dream follows at once: this one finished after
/// rereading notes, which then rest, and it left candidates on the worklist.
/// A dream that failed or reread nothing leaves the next to the usual pace.
fn catches_up(outcome: &str, reread: usize, left: bool) -> bool {
    left && reread > 0 && [LEARNED, CONFLICT].contains(&outcome)
}

/// `shown` but the notes `report` left unresolved, which stay on the worklist.
fn without_unresolved(
    mut shown: HashMap<String, ShownNote>,
    report: &DreamReport,
) -> HashMap<String, ShownNote> {
    for unresolved in &report.unresolved {
        shown.remove(&unresolved.name);
    }
    shown
}

/// Whether `last`, the project's last dream, was deferred less than
/// [`DEFERRED_BACKOFF`] before `now`.
fn backing_off(last: Option<&LearningRun>, now: i64) -> bool {
    last.is_some_and(|run| {
        run.outcome == DEFERRED
            && now - run.finished_ms.unwrap_or(run.started_ms) < millis(DEFERRED_BACKOFF)
    })
}

/// Whether the index alone makes a dream worth running: it is due, and no
/// dream started within a day of `now`, so an index a dream leaves as it was
/// waits a day rather than starting one dream after another.
fn index_alone_due(index: Option<&IndexGround>, last_dream_ms: Option<i64>, now: i64) -> bool {
    index.is_some_and(IndexGround::due)
        && last_dream_ms.is_none_or(|since| now - since >= millis(DAY))
}

/// The live notes learner runs found contradicted, by address, with why,
/// from `runs`, each `(started_ms, contradicted)`. A contradiction stays on
/// the worklist until a dream rereads the note or the note changes after
/// the run that found it, however many dreams pass it by meanwhile.
fn contradicted_notes(runs: &[(i64, String)], notes: &[Note]) -> HashMap<String, String> {
    let notes: HashMap<String, &Note> = notes.iter().map(|note| (note.address(), note)).collect();
    runs.iter()
        .filter_map(|(started_ms, run)| {
            Some((
                *started_ms,
                serde_json::from_str::<Vec<Contradiction>>(run).ok()?,
            ))
        })
        .flat_map(|(started_ms, found)| found.into_iter().map(move |found| (started_ms, found)))
        .filter(|(started_ms, found)| {
            notes.get(&found.name).is_some_and(|note| {
                note.entry.meta.created_ms <= *started_ms
                    && note.dreamed_ms.is_none_or(|dreamed| dreamed < *started_ms)
            })
        })
        .map(|(_, found)| (found.name, found.reason))
        .collect()
}

/// The index a dream may rewrite, from the project among `places`, `None`
/// when it is unreadable or the view at `room` does not fold.
fn index_ground(
    places: &[(Place, Arc<MemoryStore>)],
    notes: &[Note],
    room: usize,
) -> Option<IndexGround> {
    let (_, store) = places.iter().find(|(place, _)| *place == Place::Project)?;
    IndexGround::new(store, notes, room)
        .inspect_err(|error| warn!(scope = store.scope(), %error, "memory index unreadable"))
        .ok()
        .flatten()
}

/// Records every scope whose text may enter run `run_id`'s prompt: each
/// place a picked note lives in, and the project when its index may be
/// shown. Done before any note is read for the prompt, and whether or not
/// the run gets to claim one.
async fn enter(ground: &Ground, picked: &[Candidate], run_id: i64) -> Result<(), LearnError> {
    let addresses: Vec<&String> = picked
        .iter()
        .flat_map(|candidate| iter::once(&candidate.address).chain(&candidate.beside))
        .collect();
    let entered: Vec<Arc<MemoryStore>> = ground
        .reach
        .places
        .iter()
        .filter(|(place, _)| {
            (*place == Place::Project && ground.index.is_some())
                || addresses
                    .iter()
                    .any(|address| place.name_in(address).is_some())
        })
        .map(|(_, store)| Arc::clone(store))
        .collect();
    smol::unblock(move || {
        entered.iter().try_for_each(|store| {
            store
                .journal()
                .enter_dream(run_id, &[store.scope()])
                .map_err(MemoryError::from)
        })
    })
    .await?;
    Ok(())
}

fn note_text(note: &Note) -> NoteText<'_> {
    NoteText {
        name: &note.entry.meta.name,
        text: &note.entry.body,
    }
}

/// The words a history search for what bears on `note` looks for.
fn query_text(note: &Note) -> String {
    let mut words = name_words(&note.entry.meta.name);
    words.extend(significant_words(&note.entry.meta.heading));
    words.into_iter().collect::<Vec<_>>().join(" ")
}

/// Claims every note `picked` names for run `run_id`, and returns the ones
/// it got as the dream is shown them.
async fn claim(
    places: &[(Place, Arc<MemoryStore>)],
    picked: &[Candidate],
    run_id: i64,
    now: i64,
) -> Result<HashMap<String, ShownNote>, LearnError> {
    let wanted: Vec<(String, bool)> = picked
        .iter()
        .flat_map(|candidate| {
            let failed = candidate.source == Source::FailedCheck;
            iter::once((candidate.address.clone(), failed)).chain(
                candidate
                    .beside
                    .iter()
                    .map(|address| (address.clone(), false)),
            )
        })
        .collect();
    let clusters: HashMap<String, Cluster> = picked
        .iter()
        .filter(|candidate| candidate.source == Source::Duplicate)
        .flat_map(|candidate| {
            let cluster = |judged| Cluster {
                head: candidate.address.clone(),
                judged,
            };
            iter::once((candidate.address.clone(), cluster(None))).chain(
                candidate.beside.iter().map(move |address| {
                    (
                        address.clone(),
                        cluster(candidate.judged.get(address).copied()),
                    )
                }),
            )
        })
        .collect();
    let places = places.to_vec();
    let until = now + millis(LEASE);
    smol::unblock(move || {
        let mut shown = HashMap::new();
        for (place, store) in &places {
            let names: Vec<String> = wanted
                .iter()
                .filter_map(|(address, _)| place.name_in(address).map(str::to_owned))
                .collect();
            if names.is_empty() {
                continue;
            }
            let day_taken = match place {
                Place::Project => true,
                Place::Collection(_) => store
                    .journal()
                    .take_dream_day(store.scope(), now, now - COLLECTION_DREAM_EVERY_MS)
                    .map_err(MemoryError::from)?,
            };
            if !day_taken {
                continue;
            }
            let claimed: HashSet<String> = store
                .journal()
                .claim_notes(store.scope(), &names, run_id, now, until)
                .map_err(MemoryError::from)?
                .into_iter()
                .collect();
            let cues = store.cues()?;
            for entry in store.current()? {
                if !claimed.contains(&entry.meta.name) {
                    continue;
                }
                let address = place.address(&entry.meta.name);
                let failed = wanted
                    .iter()
                    .any(|(wanted, failed)| *wanted == address && *failed);
                let note_cues = cues.get(&entry.meta.name).cloned().unwrap_or_default();
                let origin = entry.meta.origin.clone();
                let mut note =
                    ShownNote::new(place.clone(), entry.meta.name, entry.body, note_cues);
                note.failed_check = failed;
                note.cluster = clusters.get(&address).cloned();
                note.origin = origin;
                shown.insert(address, note);
            }
        }
        Ok(shown)
    })
    .await
}

/// How a dream went: the run to record, whether the notes it reread now
/// rest, what its child run spent, and the cap that stopped it, if any.
struct DreamRan {
    finished: FinishedRun,
    rested: bool,
    tally: Tally,
    stopped: Option<&'static str>,
}

impl DreamRan {
    /// A dream that ended before its child run reported.
    fn ended(finished: FinishedRun) -> Self {
        Self {
            finished,
            rested: false,
            tally: Tally::default(),
            stopped: None,
        }
    }
}

fn idle_dream(summary: &str) -> FinishedRun {
    finished(SKIPPED, summary.to_owned(), String::new(), 0, None)
}

fn failed_dream(
    summary: String,
    model: String,
    tokens: u64,
    transcript: Option<String>,
) -> FinishedRun {
    finished(FAILED, summary, model, tokens, transcript)
}

fn finished(
    outcome: &str,
    summary: String,
    model: String,
    tokens: u64,
    transcript: Option<String>,
) -> FinishedRun {
    FinishedRun {
        outcome: outcome.to_owned(),
        model,
        tokens,
        summary,
        dropped: "[]".to_owned(),
        counts: RunCounts::default().json(),
        contradicted: "[]".to_owned(),
        through_ms: None,
        edits: Vec::new(),
        transcript,
    }
}

/// The version of each note last judged stable, by address. A store that
/// cannot say adds nothing.
fn stable_versions(places: &[(Place, Arc<MemoryStore>)]) -> HashMap<String, [u8; 32]> {
    let mut known = HashMap::new();
    for (place, store) in places {
        match store.journal().stable(store.scope()) {
            Ok(stable) => known.extend(
                stable
                    .into_iter()
                    .map(|(name, hash)| (place.address(&name), hash)),
            ),
            Err(error) => warn!(scope = store.scope(), %error, "stable notes not read"),
        }
    }
    known
}

/// Records each `(place, name, hash)` version as judged stable.
fn mark_stable(places: &[(Place, Arc<MemoryStore>)], fresh: &[(Place, String, [u8; 32])]) {
    for (place, store) in places {
        let notes: Vec<(String, [u8; 32])> = fresh
            .iter()
            .filter(|(at, ..)| at == place)
            .map(|(_, name, hash)| (name.clone(), *hash))
            .collect();
        if notes.is_empty() {
            continue;
        }
        if let Err(error) = store.journal().mark_stable(store.scope(), &notes) {
            warn!(scope = store.scope(), %error, "stable notes not recorded");
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::memory_index::{IndexRow, StoredRow};
    use caudra_storage::memory_journal::{Access, Entry, EntryKind, EntryMeta, EntryOrigin};
    use test_case::test_case;

    use super::*;

    const ONE_DREAM: usize = worklist::MAX_NOTES;
    const NOW_MS: i64 = 100 * 24 * 60 * 60 * 1000;
    const MINUTE_MS: i64 = 60 * 1000;
    const HOUR_MS: i64 = 60 * MINUTE_MS;
    const FOUND_MS: i64 = NOW_MS - 10 * HOUR_MS;
    const PORTS: &str = "ports.md";
    const REASON: &str = "the server moved to port 5000";
    const PROBLEM: &str =
        "# Problem: the server drops connections\nCurrent recommendation: bind port 0.";
    const PLAIN: &str = "# Ports\nThe server listens on 5000.";

    #[test_case(LEARNED, ONE_DREAM, true => true ; "notes_left_after_a_dream")]
    #[test_case(CONFLICT, ONE_DREAM, true => true ; "notes_left_after_a_conflict")]
    #[test_case(LEARNED, ONE_DREAM, false => false ; "the_worklist_is_empty")]
    #[test_case(FAILED, ONE_DREAM, true => false ; "a_failed_dream_backs_off")]
    #[test_case(SKIPPED, 0, true => false ; "a_dream_that_got_no_notes_backs_off")]
    #[test_case(LEARNED, 0, true => false ; "an_index_dream_backs_off")]
    #[test_case(DEFERRED, ONE_DREAM, true => false ; "a_deferred_dream_backs_off")]
    fn when_dreams_catch_up(outcome: &str, reread: usize, left: bool) -> bool {
        catches_up(outcome, reread, left)
    }

    fn last_dream(outcome: &str, finished_ms: i64) -> LearningRun {
        LearningRun {
            id: 1,
            started_ms: finished_ms - HOUR_MS,
            finished_ms: Some(finished_ms),
            from_ms: 0,
            through_ms: 0,
            outcome: outcome.to_owned(),
            model: String::new(),
            tokens: 0,
            summary: String::new(),
            dropped: String::new(),
            counts: String::new(),
            contradicted: String::new(),
            kind: DREAM.to_owned(),
        }
    }

    #[test_case(Some(last_dream(DEFERRED, NOW_MS - MINUTE_MS)) => true ; "a_dream_deferred_a_minute_ago")]
    #[test_case(Some(last_dream(DEFERRED, NOW_MS - millis(DEFERRED_BACKOFF))) => false ; "a_dream_deferred_a_backoff_ago")]
    #[test_case(Some(last_dream(LEARNED, NOW_MS - MINUTE_MS)) => false ; "a_dream_that_learned")]
    #[test_case(None => false ; "no_dream_yet")]
    fn the_next_dream_waits_out_a_deferral(last: Option<LearningRun>) -> bool {
        backing_off(last.as_ref(), NOW_MS)
    }

    fn stale_index() -> IndexGround {
        IndexGround {
            rows: vec![StoredRow {
                row: IndexRow {
                    topic: PORTS.to_owned(),
                    cue: REASON.to_owned(),
                    names: vec![PORTS.to_owned()],
                },
                current: false,
            }],
            ..IndexGround::default()
        }
    }

    /// An index a dream left stale, or one no dream manages to write, makes
    /// a dream of its own at most once a day, so it never chains dreams.
    #[test_case(Some(stale_index()), None => true ; "a_project_that_never_dreamed")]
    #[test_case(Some(stale_index()), Some(NOW_MS - HOUR_MS) => false ; "a_dream_started_within_the_day")]
    #[test_case(Some(stale_index()), Some(NOW_MS - millis(DAY)) => true ; "the_last_dream_started_a_day_ago")]
    #[test_case(Some(IndexGround::default()), None => false ; "an_index_that_is_not_due")]
    #[test_case(None, None => false ; "no_index")]
    fn the_index_alone_dreams_at_most_once_a_day(
        index: Option<IndexGround>,
        last_dream_ms: Option<i64>,
    ) -> bool {
        index_alone_due(index.as_ref(), last_dream_ms, NOW_MS)
    }

    fn ports(created_ms: i64, dreamed_ms: Option<i64>) -> Note {
        Note {
            place: Place::Project,
            entry: Entry {
                meta: EntryMeta {
                    seq: 0,
                    kind: EntryKind::Note,
                    name: PORTS.to_owned(),
                    heading: String::new(),
                    body_bytes: 0,
                    origin: EntryOrigin::External,
                    created_ms,
                    forgotten: false,
                    provenance: Default::default(),
                },
                body: String::new(),
            },
            access: Access::default(),
            cues: Vec::new(),
            dreamed_ms,
        }
    }

    /// A contradiction stays on the worklist past the dreams that did not
    /// pick its note, until one rereads the note or the note changes.
    #[test_case(ports(FOUND_MS - HOUR_MS, None) => true ; "no_dream_reread_it_yet")]
    #[test_case(ports(FOUND_MS - HOUR_MS, Some(FOUND_MS - HOUR_MS)) => true ; "a_dream_reread_it_before_the_finding")]
    #[test_case(ports(FOUND_MS - HOUR_MS, Some(FOUND_MS + HOUR_MS)) => false ; "a_dream_reread_it_since")]
    #[test_case(ports(FOUND_MS + HOUR_MS, None) => false ; "it_changed_since")]
    fn a_contradiction_waits_for_a_dream_to_reread_its_note(note: Note) -> bool {
        let found = json!([{"name": PORTS, "evidence": [], "reason": REASON}]).to_string();

        contradicted_notes(&[(FOUND_MS, found)], &[note]).contains_key(PORTS)
    }

    fn with_body(body: &str) -> Note {
        let mut note = ports(FOUND_MS, None);
        note.entry.body = body.to_owned();
        note
    }

    /// A note that refines another merges with it only when both are
    /// problem records, whose attempts then share one note.
    #[test_case(Relation::Refines, PROBLEM, PROBLEM => true ; "two_problem_records")]
    #[test_case(Relation::Refines, PROBLEM, PLAIN => false ; "a_problem_record_and_a_note")]
    #[test_case(Relation::Refines, PLAIN, PLAIN => false ; "two_notes")]
    #[test_case(Relation::Duplicate, PLAIN, PLAIN => true ; "duplicates")]
    #[test_case(Relation::Unrelated, PROBLEM, PROBLEM => false ; "unrelated_records")]
    fn what_may_merge(relation: Relation, older: &str, newer: &str) -> bool {
        mergeable(relation, &with_body(older), &with_body(newer))
    }
}
