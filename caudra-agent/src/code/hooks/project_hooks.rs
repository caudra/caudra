//! The repository's own hooks under `.caudra/hooks/`, armed with the `hooks.arm` call each
//! header documents and fired against the real engine with a scripted session and worktree.
//! Every event goes through the trigger matcher first, so a hook only sees what it listens for.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use caudra_hooks::engine::{Discard, Firing, FiringEnd, Program, run_firing};
use caudra_hooks::event::{
    ArmedReason, AutopilotView, ErrorKind, Event, EventDetail, GoalFinishedDetail, GoalVerdict,
    GoalView, IdleDetail, InputKind, SessionStatus, SessionView, StartedBy, TurnOutcome, WorkView,
};
use caudra_hooks::host::{
    ActionReply, ActionRequest, CallSite, DeliveryMode, Failure, FailureKind, GitCompare,
    GitOperation, GoalSet, HookHost, HostResult, Interruption, MessageRequest,
};
use caudra_hooks::limits::LimitRefusal;
use caudra_hooks::matcher::{TopicMatcher, first_match};
use caudra_hooks::meta::{CatchUp, Trigger, TriggerKind};
use caudra_hooks::request::{DeliveryGate, OutboxClaim, SessionSignal};
use caudra_hooks::snapshot::{FiringStatus, SettleBlocker, WaitReason};
use caudra_hooks::spec::{HookAction, HookSpec};
use caudra_hooks::untrusted::Untrusted;
use serde_json::{Map, Value, json};
use test_case::test_case;
use workcell_js_runtime::Journal;

use super::{Action, Arming, NewHook, SPEC, TIMEZONE_FIELD, parse_arming};
use crate::hooks::clock::Clock;
use crate::hooks::handle::HookHandle;
use crate::hooks::testing::{HookFixture, until};

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const HOOKS_DIR: &str = ".caudra/hooks";
const SOURCE_EXTENSION: &str = "ts";
const COMMENT: &str = "//";
const ARM_OPEN: &str = "await hooks.arm(";
const ARM_CLOSE: &str = ");";
const ARGS_FIELD: &str = "args";
const UTC: &str = "UTC";
const SEED: u64 = 7;
/// 2026-10-05T08:30:00Z.
const NOW_MS: i64 = 1_791_189_000_000;
const AT: i64 = NOW_MS / 1000;
const HOUR_MS: i64 = 3_600_000;
const HOUR_S: i64 = 3600;
const HALF_HOUR_MS: i64 = HOUR_MS / 2;
const ONE_HOUR: Duration = Duration::from_hours(1);
const QUARTER_HOUR: Duration = Duration::from_mins(15);
const SESSION_ID: &str = "session-1";
const TITLE: &str = "Worktree";
const BUILD: &str = "build";
const BRANCH: &str = "feature";
const HEAD: &str = "1111111111111111111111111111111111111111";
const BASE_HEAD: &str = "2222222222222222222222222222222222222222";
const NEW_BASE_HEAD: &str = "3333333333333333333333333333333333333333";
const UNRELATED_FIRE: &str = "fire-99";
const MUST_READ: &str = "the project hook is readable";
const MUST_DOCUMENT: &str = "the header documents its hooks.arm call as JSON";
const MUST_ARM: &str = "the documented call arms";
const MUST_CHECK: &str = "the hook type-checks";
const MUST_LISTEN: &str = "the hook listens for the event";
const AFTER_EPOCH: &str = "the scripted clock is after 1970";

const SYNC_MAIN: &str = "sync-main";
const SYNC_CRON: &str = "*/15 * * * *";
/// A known arg beside an unknown one, which the type check would refuse alone.
const BASE_ARG: &str = "base";
const BASE: &str = "main";
const SYNC_MAX_PER_HOUR: u32 = 6;
const SYNC_CURRENT: &str = "current with main";
const SYNC_ON_BASE: &str = "this checkout has the base checked out";
const SYNC_DETACHED: &str = "HEAD is detached";
const SYNC_MERGING: &str = "a git merge is in progress";
const SYNC_MISSING: &str = "no repository or local base branch";
const SYNC_UNAVAILABLE: &str = "git comparison failed: unavailable";
const SYNC_ASKED: &str = "already asked for this base commit within the last hour";
const SYNC_NUDGED: &str = "already added a sync todo for this base commit";
const SYNC_BLOCKED: &str = "blocked on this base commit";
const SYNC_PASSING: &str = "the sync turn hit a passing error, the next check asks again";
const SYNC_IDLE_LEAD: &str = "Sync this worktree with main: 1 commits arrived (now 2222222222222222222222222222222222222222).";
const SYNC_NEW_LEAD: &str = "Sync this worktree with main: 2 commits arrived (now 3333333333333333333333333333333333333333).";
const SYNC_GUIDE_LEAD: &str = "main gained 1 commits (now 2222222222222222222222222222222222222222). Add the todo `Sync with main` as the last item of your list";
const SYNC_POLICY_HEADER: &str = "Sync policy:";
const SYNC_MARKER: &str = "SYNC-MAIN:";
const SYNC_BLOCKED_REPLY: &str = "Both sides rewrote the parser.\nSYNC-MAIN: BLOCKED";
const SYNC_BLOCKED_NOTICE: &str = "sync-main is blocked on main at 2222222222222222222222222222222222222222. The transcript says what a person must decide. Arm sync-main again after resolving it.";
const SYNC_WAIT_REPLY: &str = "A subagent is still running.\nSYNC-MAIN: WAIT";
const SYNC_WAIT_NOTICE: &str = "sync-main has waited 12 hours for a safe point to sync with main at 2222222222222222222222222222222222222222. Check the session's current work.";
const SYNC_DISARMED: &str = "sync-main disarmed: ";
const SYNC_POLICY: [&str; 6] = [
    "Work only at a safe point.",
    "git log --reverse --format=fuller HEAD..main",
    "git merge-tree --write-tree HEAD main",
    "Never rebase, push, or touch the main checkout",
    "Run `make check`",
    "SYNC-MAIN: DONE, SYNC-MAIN: WAIT, or SYNC-MAIN: BLOCKED",
];

const PSTACK_SYNC: &str = "pstack-sync";
const PSTACK_CRON: &str = "*/30 * * * *";
const MAIN_WORKTREE_ARG: &str = "main_worktree";
const RUN: &str = "pstack-sync run 2026-10-05, ";
const STEP_SYNC: &str = "step 1 of 4, sync:";
const STEP_PULL: &str = "step 2 of 4, pull:";
const STEP_TRANSLATE: &str = "step 3 of 4, translate:";
const STEP_VALIDATE: &str = "step 4 of 4, validate:";
const CONTINUATION_LIMIT: u32 = 40;
const GOAL_SAFEGUARD: &str = "Never push, and change nothing in /home/me/caudra.";
const LAND_SAFEGUARDS: [&str; 2] = [
    "Never push.",
    "Never commit, stash, reset, or resolve anything in /home/me/caudra",
];
const LAND_LEAD: &str = "Land the pstack-sync run 2026-10-05 on local main.";
const LAND_REQUEST: &str = "Land the pstack-sync run ";
const ONE_DAY: Duration = Duration::from_hours(24);
const CLAIM_ANSWERED: &str = "the runtime answers a claim";
const STEP_HELD: &str = "a limit held the step's goal";
const LANDING_HELD: &str = "a limit held the landing request";
const LANDED: &str = "Fast-forwarded main.\nPSTACK-SYNC LAND: DONE";
const LANDED_NOTICE: &str = "pstack-sync landed the 2026-10-05 pstack update on main. Report: target/pstack-sync/2026-10-05.md in the pstack-sync worktree.";
const LAND_WAIT: &str = "The main checkout has changes.\nPSTACK-SYNC LAND: WAIT";
const LAND_BUSY: &str = "the main checkout is busy, the next check asks again";
const LAND_IN_PROGRESS: &str = "landing in progress";
const LAND_PASSING: &str = "the landing turn hit a passing error, the next check asks again";
const NOT_LANDING: &str = "not a landing turn";
const LAND_NOTHING_TO_REVIEW: &str = "PSTACK-SYNC REVIEW\nPSTACK-SYNC LAND: NOTHING";
const NOTHING_NOTICE: &str = "pstack-sync found nothing to land on 2026-10-05, and some findings need a person: see target/pstack-sync/2026-10-05.md in the pstack-sync worktree.";
const LAND_FAILED: &str = "PSTACK-SYNC LAND: FAILED, not a fast-forward";
const FAILED_NOTICE: &str = "pstack-sync could not land the 2026-10-05 run. The transcript says why. Arm pstack-sync again to retry.";
const LAND_STALE: &str = "main moved.\nPSTACK-SYNC LAND: STALE";
const MAX_LAND_ASKS: i64 = 4;
const UNANSWERED_NOTICE: &str = "pstack-sync stopped: it asked 4 times to land the 2026-10-05 run and got no reply. Check /hooks for why its requests wait, then arm pstack-sync again.";
const LAND_WAIT_NOTICE: &str = "pstack-sync has waited 12 hours to land on main, because /home/me/caudra is busy: changed or untracked files, another branch, or an operation in progress.";
const HALTED: &str = "halted: arm pstack-sync again to resume";
const RUN_DONE: &str = "today's run is done";
const BEFORE_NINE: &str = "before 9:00";
const START_HOUR_ARG: &str = "start_hour";
const NINE: i64 = 9;
const STEP_RUNNING: &str = "the sync step is in progress";
const STEP_QUEUED: &str = "the sync step's goal waits to start";
const LOOPING_NOTICE: &str = "pstack-sync's sync step of the 2026-10-05 run has had its goal open for over 6 hours, so it may be looping. Check the session: /goal clear stops the step, and arming pstack-sync again retries it.";
const UNSTARTED_NOTICE: &str = "pstack-sync's sync step of the 2026-10-05 run has waited over 6 hours for its goal to start. Check /hooks for why its request waits.";
const GONE_NOTICE: &str = "pstack-sync stopped: the sync goal of the 2026-10-05 run ended without finishing. Arm pstack-sync again to retry the step.";
const STALLED_NOTICE: &str = "pstack-sync's sync step of the 2026-10-05 run stopped making progress, and its goal stays open. Check the session: a reply there lets it go on, /goal clear stops the step, and arming pstack-sync again retries it.";
const ALREADY_STUCK: &str = "already told that this step is stuck";
const IMPOSSIBLE_NOTICE: &str = "pstack-sync stopped at the sync step of the 2026-10-05 run: the goal was impossible. Fix what blocked it, then arm pstack-sync again.";
const CLEARED_NOTICE: &str = "pstack-sync stopped at the sync step of the 2026-10-05 run: the goal was cleared. Fix what blocked it, then arm pstack-sync again.";
const ARMED_ON_RESUME: &str = "armed on resume, the next check carries on";
const ARMED_ON_UNPAUSE: &str = "armed on unpaused, the next check carries on";
const NO_AUTOPILOT_NOTICE: &str =
    "pstack-sync cannot start today's run: autopilot is not engaged, run /autopilot.";
const PSTACK_DISARMED: &str = "pstack-sync disarmed: ";

/// Answers every action, echoing a goal's condition, and records what the firing asked for.
struct ScriptedHost {
    now_ms: i64,
    comparison: Result<Option<GitCompare>, Failure>,
    requests: RefCell<Vec<ActionRequest>>,
}

impl HookHost for ScriptedHost {
    fn now_ms(&self) -> i64 {
        self.now_ms
    }

    fn git_compare(&self, _base: &str) -> Result<Option<GitCompare>, Failure> {
        self.comparison.clone()
    }

    fn interrupted(&self) -> Option<Interruption> {
        None
    }

    fn admit(&self) -> Result<(), LimitRefusal> {
        Ok(())
    }

    fn act(&self, _site: CallSite, request: ActionRequest) -> HostResult<ActionReply> {
        let reply = match &request {
            ActionRequest::SetGoal(goal) => ActionReply::GoalSet(GoalSet {
                condition: goal.condition.clone(),
            }),
            _ => ActionReply::Done,
        };
        self.requests.borrow_mut().push(request);
        Ok(reply)
    }
}

/// The project hooks name no topic, so no topic pattern ever matches.
struct NoTopics;

impl TopicMatcher for NoTopics {
    fn matches(&self, _pattern: &str, _topic: &str) -> bool {
        false
    }
}

struct Fired {
    fire_id: String,
    end: FiringEnd,
    requests: Vec<ActionRequest>,
}

impl Fired {
    fn message_requests(&self) -> Vec<&MessageRequest> {
        self.requests
            .iter()
            .filter_map(|request| match request {
                ActionRequest::Message(message) => Some(message),
                _ => None,
            })
            .collect()
    }

    fn messages(&self) -> Vec<(&str, DeliveryMode)> {
        self.message_requests()
            .into_iter()
            .map(|message| (message.text.as_str(), message.delivery))
            .collect()
    }

    fn goals(&self) -> Vec<(&str, Option<u32>)> {
        self.requests
            .iter()
            .filter_map(|request| match request {
                ActionRequest::SetGoal(goal) => {
                    Some((goal.condition.as_str(), goal.continuation_limit))
                }
                _ => None,
            })
            .collect()
    }

    fn notices(&self) -> Vec<&str> {
        self.requests
            .iter()
            .filter_map(|request| match request {
                ActionRequest::Notify { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// The reason the firing disarmed its hook with.
    fn done(&self) -> Option<&str> {
        self.requests.iter().find_map(|request| match request {
            ActionRequest::Done { reason } => Some(reason.as_str()),
            _ => None,
        })
    }

    /// Whether the firing asked the session for nothing: no message, goal or notice.
    fn quiet(&self) -> bool {
        self.messages().is_empty() && self.goals().is_empty() && self.notices().is_empty()
    }
}

/// A project hook armed with its documented call, with the state its firings leave.
struct ProjectHook {
    program: Program,
    args: Map<String, Value>,
    state: Value,
    firings: usize,
}

impl ProjectHook {
    fn load(name: &str) -> Self {
        Self::armed(name, |_| {}).expect(MUST_CHECK)
    }

    /// `name` armed with its documented args, changed by `edit`.
    fn with_args(name: &str, edit: impl FnOnce(&mut Value)) -> Self {
        Self::armed(name, |spec| {
            let args = spec
                .as_object_mut()
                .expect(MUST_DOCUMENT)
                .entry(ARGS_FIELD)
                .or_insert_with(|| json!({}));
            edit(args);
        })
        .expect(MUST_CHECK)
    }

    /// Arms `name` with its documented call, changed by `edit`, in UTC so the clock is fixed.
    fn armed(name: &str, edit: impl FnOnce(&mut Value)) -> Result<Self, String> {
        let (spec, args) = documented_arming(name, edit);
        let program =
            smol::block_on(Program::check_spec(&spec)).map_err(|error| error.to_string())?;
        Ok(Self {
            program,
            args,
            state: json!({}),
            firings: 0,
        })
    }

    /// Whether the scheduler or the trigger matcher hands the event to this hook.
    fn listens_for(&self, detail: &EventDetail) -> bool {
        let triggers = &self.program.meta().triggers;
        match detail {
            EventDetail::Schedule { .. } => triggers
                .iter()
                .any(|trigger| matches!(trigger, Trigger::Schedule(_))),
            _ => first_match(triggers, detail, &NoTopics).is_some(),
        }
    }

    fn fire(&mut self, detail: EventDetail, session: SessionView, host: ScriptedHost) -> Fired {
        assert!(self.listens_for(&detail), "{MUST_LISTEN}: {detail:?}");
        self.firings += 1;
        let event = Event {
            fire_id: format!("fire-{}", self.firings),
            at: host.now_ms / 1000,
            session,
            detail,
        };
        let start = u64::try_from(host.now_ms).expect(AFTER_EPOCH);
        let outcome = run_firing(
            Firing {
                program: &self.program,
                event: &event,
                state: &self.state,
                args: &self.args,
                host: &host,
            },
            Journal::new(self.program.start_record(SEED, start)),
            Discard,
        );
        if let Some(change) = outcome.state {
            self.state = change.state;
        }
        Fired {
            fire_id: event.fire_id,
            end: outcome.end,
            requests: host.requests.into_inner(),
        }
    }
}

/// The spec and args of `name`'s documented call, changed by `edit`, in UTC so the clock is
/// fixed.
fn documented_arming(name: &str, edit: impl FnOnce(&mut Value)) -> (HookSpec, Map<String, Value>) {
    let mut spec = documented_spec(&read_hook(name));
    spec[TIMEZONE_FIELD] = json!(UTC);
    edit(&mut spec);
    let Ok(Arming::New(hook)) = parse_arming(&Map::from_iter([(SPEC.to_owned(), spec)])) else {
        panic!("{MUST_ARM}: {name}");
    };
    let NewHook {
        meta, action, args, ..
    } = *hook;
    let Action::File(path) = action else {
        panic!("{MUST_ARM}: {name} reads its handler from its own file");
    };
    assert_eq!(PathBuf::from(&path), hook_path(name), "{MUST_ARM}: {name}");
    let spec = HookSpec {
        action: HookAction::Source(read_hook(name)),
        delivery: None,
        meta: Some(meta),
    };
    (spec, args)
}

fn hook_path(name: &str) -> PathBuf {
    PathBuf::from(HOOKS_DIR)
        .join(name)
        .with_extension(SOURCE_EXTENSION)
}

fn read_hook(name: &str) -> String {
    fs::read_to_string(PathBuf::from(REPOSITORY).join(hook_path(name))).expect(MUST_READ)
}

/// The spec that the `hooks.arm` call in a hook's leading comment passes.
pub(super) fn documented_spec(source: &str) -> Value {
    let header = source
        .lines()
        .map_while(|line| line.strip_prefix(COMMENT))
        .collect::<Vec<_>>()
        .join("\n");
    let spec = header
        .split_once(ARM_OPEN)
        .and_then(|(_, call)| call.split_once(ARM_CLOSE))
        .map(|(spec, _)| spec)
        .expect(MUST_DOCUMENT);
    serde_json::from_str(spec).expect(MUST_DOCUMENT)
}

pub(super) fn project_hook(name: &str) -> (PathBuf, String) {
    (hook_path(name), read_hook(name))
}

fn session(status: SessionStatus, autopilot: bool) -> SessionView {
    SessionView {
        id: SESSION_ID.to_owned(),
        title: Untrusted::text(TITLE),
        name: None,
        mode: BUILD.to_owned(),
        status,
        status_since: AT,
        goal: None,
        autopilot: autopilot.then_some(AutopilotView {
            owns_goal: false,
            waiting: false,
        }),
        cost: None,
        groups: Vec::new(),
        work: WorkView::default(),
    }
}

/// An autopilot session idle since `since`, with no goal.
fn idle_since(since: i64) -> SessionView {
    SessionView {
        status_since: since,
        ..session(SessionStatus::Idle, true)
    }
}

/// An autopilot session working on the goal `condition`.
fn working_on(condition: &str) -> SessionView {
    SessionView {
        goal: Some(GoalView {
            condition: condition.to_owned(),
            evaluations: 1,
        }),
        ..session(SessionStatus::Working, true)
    }
}

fn scheduled() -> EventDetail {
    EventDetail::Schedule {
        scheduled_for: AT,
        late_by_s: 0,
    }
}

fn armed(reason: ArmedReason) -> EventDetail {
    EventDetail::Armed { reason }
}

/// The end of a turn `started_by` started, with its outcome and final `reply`.
fn turn_ended(
    started_by: StartedBy,
    outcome: TurnOutcome,
    error_kind: Option<ErrorKind>,
    reply: &str,
) -> EventDetail {
    EventDetail::Idle(idle_detail(started_by, outcome, error_kind, reply))
}

fn idle_detail(
    started_by: StartedBy,
    outcome: TurnOutcome,
    error_kind: Option<ErrorKind>,
    reply: &str,
) -> IdleDetail {
    IdleDetail {
        outcome,
        error_kind,
        error: None,
        started_by,
        hooks: Vec::new(),
        runs: 1,
        busy_s: 60,
        cost: None,
        work: Vec::new(),
        last_response: Untrusted::text(reply),
    }
}

fn started_by(hook: &str, fire_id: &str) -> StartedBy {
    StartedBy::Hook {
        hook: hook.to_owned(),
        fire_id: fire_id.to_owned(),
    }
}

/// The end of the turn that `fire_id` of `hook` started, with its final `reply`.
fn replied(hook: &str, fire_id: &str, reply: &str) -> EventDetail {
    turn_ended(
        started_by(hook, fire_id),
        TurnOutcome::Completed,
        None,
        reply,
    )
}

/// The turn that `fire_id` of `hook` started failed on a passing network error.
fn dropped(hook: &str, fire_id: &str) -> EventDetail {
    turn_ended(
        started_by(hook, fire_id),
        TurnOutcome::Error,
        Some(ErrorKind::Network),
        "",
    )
}

fn goal_finished(condition: &str, verdict: GoalVerdict) -> EventDetail {
    EventDetail::GoalFinished(goal_detail(condition, verdict))
}

fn goal_detail(condition: &str, verdict: GoalVerdict) -> GoalFinishedDetail {
    GoalFinishedDetail {
        verdict,
        condition: condition.to_owned(),
        reason: Untrusted::text(""),
        evaluations: 1,
        duration_s: 600,
        cost: None,
        autopilot: true,
    }
}

fn goal_met(condition: &str) -> EventDetail {
    goal_finished(condition, GoalVerdict::Met)
}

fn skipped(reason: &str) -> FiringEnd {
    FiringEnd::Skipped {
        reason: reason.to_owned(),
    }
}

fn host(comparison: Result<Option<GitCompare>, Failure>) -> ScriptedHost {
    ScriptedHost {
        now_ms: NOW_MS,
        comparison,
        requests: RefCell::default(),
    }
}

/// A host whose clock reads `offset_ms` past the scripted now.
fn later(offset_ms: i64, host: ScriptedHost) -> ScriptedHost {
    ScriptedHost {
        now_ms: NOW_MS + offset_ms,
        ..host
    }
}

/// The host pstack-sync runs against: it never compares branches.
fn clock(offset_ms: i64) -> ScriptedHost {
    later(offset_ms, host(Ok(None)))
}

fn worktree(
    branch: Option<&str>,
    behind: u32,
    operation: Option<GitOperation>,
    base_head: &str,
) -> ScriptedHost {
    host(Ok(Some(GitCompare {
        branch: branch.map(Untrusted::text),
        head: HEAD.to_owned(),
        base_head: base_head.to_owned(),
        ahead: 1,
        behind,
        operation,
    })))
}

fn behind() -> ScriptedHost {
    worktree(Some(BRANCH), 1, None, BASE_HEAD)
}

fn moved() -> ScriptedHost {
    worktree(Some(BRANCH), 2, None, NEW_BASE_HEAD)
}

fn idle() -> SessionView {
    session(SessionStatus::Idle, false)
}

fn unavailable() -> ScriptedHost {
    host(Err(Failure::new(FailureKind::Unavailable, SYNC_MISSING)))
}

#[test]
fn sync_main_listens_for_what_its_header_documents() {
    let sync = ProjectHook::load(SYNC_MAIN);

    let [
        Trigger::Schedule(schedule),
        Trigger::Armed,
        Trigger::Idle { delay },
    ] = &sync.program.meta().triggers[..]
    else {
        panic!(
            "schedule, armed and idle: {:?}",
            sync.program.meta().triggers
        );
    };
    assert_eq!(schedule.expression, SYNC_CRON);
    assert_eq!(schedule.catch_up, CatchUp::Once);
    assert_eq!(*delay, Duration::ZERO);
    assert_eq!(
        sync.program.meta().limits.max_per_hour,
        Some(SYNC_MAX_PER_HOUR)
    );
}

#[test]
fn pstack_sync_listens_for_what_its_header_documents() {
    let sync = ProjectHook::load(PSTACK_SYNC);

    let [
        Trigger::Schedule(schedule),
        Trigger::Armed,
        Trigger::GoalFinished { verdicts },
        Trigger::Idle { delay },
    ] = &sync.program.meta().triggers[..]
    else {
        panic!(
            "schedule, armed, goal_finished and idle: {:?}",
            sync.program.meta().triggers
        );
    };
    assert_eq!(schedule.expression, PSTACK_CRON);
    assert_eq!(schedule.catch_up, CatchUp::Once);
    assert_eq!(
        verdicts,
        &[
            GoalVerdict::Met,
            GoalVerdict::Impossible,
            GoalVerdict::Cleared,
            GoalVerdict::Stalled
        ]
    );
    assert_eq!(*delay, Duration::ZERO);
}

#[test_case(SYNC_MAIN; "sync_main")]
#[test_case(PSTACK_SYNC; "pstack_sync")]
fn a_project_hook_hears_goal_ends_only_when_it_names_them(name: &str) {
    let sync = ProjectHook::load(name);

    let goal_ends = sync.listens_for(&goal_met(RUN));

    assert_eq!(goal_ends, name == PSTACK_SYNC);
    assert!(!sync.listens_for(&EventDetail::NeedsInput {
        input: InputKind::Permission,
        tool: None,
        waiting_s: 0,
    }));
}

#[test_case(worktree(Some(BRANCH), 0, None, BASE_HEAD), SYNC_CURRENT; "current")]
#[test_case(worktree(Some("main"), 1, None, BASE_HEAD), SYNC_ON_BASE; "base_checked_out")]
#[test_case(worktree(None, 1, None, BASE_HEAD), SYNC_DETACHED; "detached")]
#[test_case(worktree(Some(BRANCH), 1, Some(GitOperation::Merge), BASE_HEAD), SYNC_MERGING; "merge_in_progress")]
#[test_case(host(Ok(None)), SYNC_MISSING; "no_repository")]
#[test_case(unavailable(), SYNC_UNAVAILABLE; "comparison_unavailable")]
fn sync_main_spends_no_turn_while_nothing_needs_a_sync(host: ScriptedHost, reason: &str) {
    let mut sync = ProjectHook::load(SYNC_MAIN);

    let fired = sync.fire(scheduled(), idle(), host);

    assert_eq!(fired.end, skipped(reason));
    assert!(fired.quiet(), "{:?}", fired.requests);
}

#[test]
fn sync_main_skips_a_turn_end_while_git_is_unavailable() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), idle(), behind());

    let fired = sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_BLOCKED_REPLY),
        idle(),
        unavailable(),
    );
    let retried = sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_BLOCKED_REPLY),
        idle(),
        behind(),
    );

    assert_eq!(fired.end, skipped(SYNC_UNAVAILABLE));
    assert!(fired.quiet(), "{:?}", fired.requests);
    assert_eq!(retried.notices(), [SYNC_BLOCKED_NOTICE]);
}

#[test_case(SessionStatus::Idle, DeliveryMode::Settled, SYNC_IDLE_LEAD, SYNC_ASKED; "an_idle_session_gets_a_turn")]
#[test_case(SessionStatus::Working, DeliveryMode::Guide, SYNC_GUIDE_LEAD, SYNC_NUDGED; "a_working_session_is_guided")]
fn sync_main_asks_once_per_base_commit(
    status: SessionStatus,
    delivery: DeliveryMode,
    lead: &str,
    repeat: &str,
) {
    let mut sync = ProjectHook::load(SYNC_MAIN);

    let first = sync.fire(scheduled(), session(status, false), behind());
    let again = sync.fire(scheduled(), session(status, false), behind());
    let moved = sync.fire(scheduled(), session(status, false), moved());

    assert_eq!(first.end, FiringEnd::Completed);
    let [(text, sent)] = first.messages()[..] else {
        panic!("one message: {:?}", first.requests);
    };
    assert_eq!(sent, delivery);
    assert!(text.starts_with(lead), "{text}");
    assert_eq!(again.end, skipped(repeat));
    assert!(again.quiet(), "{:?}", again.requests);
    assert_eq!(moved.messages().len(), 1, "{:?}", moved.requests);
}

#[test]
fn sync_main_sends_the_policy_only_with_a_request_that_expires_before_it_asks_again() {
    let mut sync = ProjectHook::load(SYNC_MAIN);

    let fired = sync.fire(scheduled(), idle(), behind());

    let [request] = fired.message_requests()[..] else {
        panic!("one request: {:?}", fired.requests);
    };
    for policy in SYNC_POLICY {
        assert!(
            request.text.contains(policy),
            "{policy} missing from {}",
            request.text
        );
    }
    assert_eq!(request.expires, Some(ONE_HOUR));
}

#[test]
fn sync_main_guides_a_working_turn_with_a_todo_only() {
    let mut sync = ProjectHook::load(SYNC_MAIN);

    let fired = sync.fire(
        scheduled(),
        session(SessionStatus::Working, false),
        behind(),
    );

    let [nudge] = fired.message_requests()[..] else {
        panic!("one nudge: {:?}", fired.requests);
    };
    assert!(!nudge.text.contains(SYNC_POLICY_HEADER), "{}", nudge.text);
    assert!(!nudge.text.contains(SYNC_MARKER), "{}", nudge.text);
    assert_eq!(nudge.expires, Some(QUARTER_HOUR));
}

#[test]
fn sync_main_reads_a_blocked_reply_and_waits_for_a_manual_arming() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), idle(), behind());

    let blocked = sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_BLOCKED_REPLY),
        idle(),
        behind(),
    );
    let later = sync.fire(scheduled(), idle(), behind());
    let resumed = sync.fire(armed(ArmedReason::Resume), idle(), behind());
    let rearmed = sync.fire(armed(ArmedReason::Manual), idle(), behind());

    assert_eq!(blocked.end, FiringEnd::Completed);
    assert_eq!(blocked.notices(), [SYNC_BLOCKED_NOTICE]);
    assert!(blocked.messages().is_empty());
    assert_eq!(later.end, skipped(SYNC_BLOCKED));
    assert_eq!(resumed.end, skipped(SYNC_BLOCKED));
    assert_eq!(rearmed.messages().len(), 1, "{:?}", rearmed.requests);
}

#[test]
fn sync_main_holds_a_blocked_reply_against_the_commit_it_asked_about() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), idle(), behind());

    let blocked = sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_BLOCKED_REPLY),
        idle(),
        moved(),
    );
    let next = sync.fire(scheduled(), idle(), moved());

    assert_eq!(blocked.notices(), [SYNC_BLOCKED_NOTICE]);
    let [(text, _)] = next.messages()[..] else {
        panic!("a request for the newer commit: {:?}", next.requests);
    };
    assert!(text.starts_with(SYNC_NEW_LEAD), "{text}");
}

#[test]
fn sync_main_holds_a_wait_reply_against_the_commit_it_asked_about() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), idle(), behind());
    let waited = sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_WAIT_REPLY),
        idle(),
        moved(),
    );

    let half_day_on_new = sync.fire(scheduled(), idle(), later(12 * HOUR_MS, moved()));

    let [(text, _)] = waited.messages()[..] else {
        panic!("a request for the newer commit: {:?}", waited.requests);
    };
    assert!(text.starts_with(SYNC_NEW_LEAD), "{text}");
    assert!(
        half_day_on_new.notices().is_empty(),
        "{:?}",
        half_day_on_new.requests
    );
}

#[test]
fn sync_main_notifies_once_after_waiting_for_a_safe_point() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), idle(), behind());
    sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_WAIT_REPLY),
        idle(),
        behind(),
    );
    let half_day = || later(12 * HOUR_MS, behind());

    let noticed = sync.fire(scheduled(), idle(), half_day());
    let quiet = sync.fire(
        scheduled(),
        session(SessionStatus::Working, false),
        half_day(),
    );

    assert_eq!(noticed.notices(), [SYNC_WAIT_NOTICE]);
    assert_eq!(noticed.messages().len(), 1, "{:?}", noticed.requests);
    assert!(quiet.notices().is_empty(), "{:?}", quiet.requests);
}

#[test]
fn sync_main_reads_the_reply_to_a_request_held_past_its_next_ask() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let first = sync.fire(scheduled(), idle(), behind());
    let second = sync.fire(scheduled(), idle(), later(HOUR_MS, behind()));

    let blocked = sync.fire(
        replied(SYNC_MAIN, &first.fire_id, SYNC_BLOCKED_REPLY),
        idle(),
        later(HOUR_MS, behind()),
    );

    assert_eq!(second.messages().len(), 1, "{:?}", second.requests);
    assert_eq!(blocked.notices(), [SYNC_BLOCKED_NOTICE]);
}

#[test_case(StartedBy::User; "a_user_turn")]
#[test_case(started_by(SYNC_MAIN, UNRELATED_FIRE); "an_unrelated_hook_turn")]
fn sync_main_reads_no_marker_from_a_turn_it_did_not_ask_for(starter: StartedBy) {
    let mut sync = ProjectHook::load(SYNC_MAIN);

    let fired = sync.fire(
        turn_ended(starter, TurnOutcome::Completed, None, SYNC_BLOCKED_REPLY),
        idle(),
        behind(),
    );

    assert!(fired.notices().is_empty(), "{:?}", fired.requests);
    let [(text, delivery)] = fired.messages()[..] else {
        panic!("a sync request: {:?}", fired.requests);
    };
    assert!(text.starts_with(SYNC_IDLE_LEAD), "{text}");
    assert_eq!(delivery, DeliveryMode::Settled);
}

#[test]
fn sync_main_asks_again_after_its_turn_hits_a_passing_error() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), idle(), behind());

    let dropped = sync.fire(dropped(SYNC_MAIN, &asked.fire_id), idle(), behind());
    let retried = sync.fire(scheduled(), idle(), later(HOUR_MS, behind()));

    assert_eq!(dropped.end, skipped(SYNC_PASSING));
    assert!(dropped.quiet(), "{:?}", dropped.requests);
    assert_eq!(retried.messages().len(), 1, "{:?}", retried.requests);
}

#[test]
fn sync_main_forgets_its_requests_once_current() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    sync.fire(scheduled(), idle(), behind());

    let current = sync.fire(
        scheduled(),
        idle(),
        worktree(Some(BRANCH), 0, None, BASE_HEAD),
    );

    assert_eq!(current.end, skipped(SYNC_CURRENT));
    assert_eq!(sync.state, json!({}));
}

#[test_case("brief_over", json!(0), None; "brief_over_at_its_minimum")]
#[test_case("brief_over", json!(10000), None; "brief_over_at_its_maximum")]
#[test_case("brief_over", json!(-1), Some(r#""brief_over" must be a whole number from 0 to 10000, not -1"#); "brief_over_below")]
#[test_case("brief_over", json!(10001), Some(r#""brief_over" must be a whole number from 0 to 10000, not 10001"#); "brief_over_above")]
#[test_case("notice_hours", json!(1), None; "notice_hours_at_its_minimum")]
#[test_case("notice_hours", json!(168), None; "notice_hours_at_its_maximum")]
#[test_case("notice_hours", json!(0), Some(r#""notice_hours" must be a whole number from 1 to 168, not 0"#); "notice_hours_below")]
#[test_case("notice_hours", json!(169), Some(r#""notice_hours" must be a whole number from 1 to 168, not 169"#); "notice_hours_above")]
#[test_case("notice_hours", json!(1.5), Some(r#""notice_hours" must be a whole number from 1 to 168, not 1.5"#); "notice_hours_fractional")]
#[test_case(BASE_ARG, json!(""), Some(r#""base" is empty"#); "empty_base")]
#[test_case("bsae", json!("main"), Some(r#"unknown arg "bsae""#); "unknown_arg")]
fn sync_main_checks_its_args(name: &str, value: Value, problem: Option<&str>) {
    let mut sync = ProjectHook::with_args(SYNC_MAIN, |args| {
        args[BASE_ARG] = json!(BASE);
        args[name] = value;
    });

    let fired = sync.fire(armed(ArmedReason::Manual), idle(), behind());

    assert_eq!(fired.end, FiringEnd::Completed);
    assert_eq!(fired.done(), problem);
    match problem {
        Some(problem) => {
            assert_eq!(
                fired.notices(),
                [format!(
                    "{SYNC_DISARMED}{problem}. Arm it again with that fixed."
                )]
            );
            assert!(fired.messages().is_empty(), "{:?}", fired.requests);
        }
        None => assert_eq!(fired.messages().len(), 1, "{:?}", fired.requests),
    }
}

#[test]
fn pstack_sync_needs_its_paths_to_arm() {
    let refused = ProjectHook::armed(PSTACK_SYNC, |spec| {
        spec[ARGS_FIELD] = json!({});
    });

    let Err(error) = refused else {
        panic!("arming without the paths must fail the type check");
    };
    assert!(error.contains(MAIN_WORKTREE_ARG), "{error}");
}

#[test_case(START_HOUR_ARG, json!(0), None; "start_hour_at_its_minimum")]
#[test_case(START_HOUR_ARG, json!(23), None; "start_hour_at_its_maximum")]
#[test_case(START_HOUR_ARG, json!(-1), Some(r#""start_hour" must be a whole number from 0 to 23, not -1"#); "start_hour_below")]
#[test_case(START_HOUR_ARG, json!(24), Some(r#""start_hour" must be a whole number from 0 to 23, not 24"#); "start_hour_above")]
#[test_case(START_HOUR_ARG, json!(7.5), Some(r#""start_hour" must be a whole number from 0 to 23, not 7.5"#); "start_hour_fractional")]
#[test_case("continuation_limit", json!(1), None; "continuation_limit_at_its_minimum")]
#[test_case("continuation_limit", json!(100), None; "continuation_limit_at_its_maximum")]
#[test_case("continuation_limit", json!(0), Some(r#""continuation_limit" must be a whole number from 1 to 100, not 0"#); "continuation_limit_below")]
#[test_case("continuation_limit", json!(101), Some(r#""continuation_limit" must be a whole number from 1 to 100, not 101"#); "continuation_limit_above")]
#[test_case("wait_notice_hours", json!(168), None; "wait_notice_hours_at_its_maximum")]
#[test_case("wait_notice_hours", json!(0), Some(r#""wait_notice_hours" must be a whole number from 1 to 168, not 0"#); "wait_notice_hours_below")]
#[test_case("step_notice_hours", json!(1), None; "step_notice_hours_at_its_minimum")]
#[test_case("step_notice_hours", json!(169), Some(r#""step_notice_hours" must be a whole number from 1 to 168, not 169"#); "step_notice_hours_above")]
#[test_case(MAIN_WORKTREE_ARG, json!(""), Some(r#""main_worktree" is empty"#); "empty_main_worktree")]
#[test_case("start_hours", json!(7), Some(r#"unknown arg "start_hours""#); "unknown_arg")]
fn pstack_sync_checks_its_args(name: &str, value: Value, problem: Option<&str>) {
    let mut sync = ProjectHook::with_args(PSTACK_SYNC, |args| args[name] = value);

    let fired = sync.fire(
        armed(ArmedReason::Manual),
        session(SessionStatus::Idle, true),
        clock(0),
    );

    assert_eq!(fired.end, FiringEnd::Completed);
    assert_eq!(fired.done(), problem);
    match problem {
        Some(problem) => {
            assert_eq!(
                fired.notices(),
                [format!(
                    "{PSTACK_DISARMED}{problem}. Arm it again with that fixed."
                )]
            );
            assert!(fired.goals().is_empty(), "{:?}", fired.requests);
        }
        None => assert_eq!(fired.goals().len(), 1, "{:?}", fired.requests),
    }
}

/// Runs pstack-sync from a manual arming through every step's goal to its landing request,
/// and hands back the landing firing.
fn through_every_step(sync: &mut ProjectHook) -> Fired {
    let mut fired = sync.fire(
        armed(ArmedReason::Manual),
        session(SessionStatus::Idle, true),
        clock(0),
    );
    for step in [STEP_SYNC, STEP_PULL, STEP_TRANSLATE, STEP_VALIDATE] {
        assert_eq!(fired.end, FiringEnd::Completed);
        let [(condition, limit)] = fired.goals()[..] else {
            panic!("one goal per step: {:?}", fired.requests);
        };
        assert!(
            condition.starts_with(&format!("{RUN}{step}")),
            "{condition}"
        );
        assert!(condition.ends_with(GOAL_SAFEGUARD), "{condition}");
        assert_eq!(limit, Some(CONTINUATION_LIMIT));
        let condition = condition.to_owned();
        fired = sync.fire(
            goal_met(&condition),
            session(SessionStatus::Idle, true),
            clock(0),
        );
    }
    fired
}

/// Starts today's run from the schedule and hands back the sync step's goal.
fn scheduled_run(sync: &mut ProjectHook) -> String {
    let started = sync.fire(scheduled(), idle_since(AT), clock(0));
    assert_eq!(started.end, FiringEnd::Completed);
    let [(condition, limit)] = started.goals()[..] else {
        panic!("the sync step's goal: {:?}", started.requests);
    };
    assert!(
        condition.starts_with(&format!("{RUN}{STEP_SYNC}")),
        "{condition}"
    );
    assert_eq!(limit, Some(CONTINUATION_LIMIT));
    condition.to_owned()
}

#[test]
fn pstack_sync_starts_the_days_run_on_schedule() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let condition = scheduled_run(&mut sync);

    let queued = sync.fire(scheduled(), idle_since(AT), clock(HALF_HOUR_MS));
    let running = sync.fire(scheduled(), working_on(&condition), clock(HOUR_MS));

    assert_eq!(queued.end, skipped(STEP_QUEUED));
    assert_eq!(running.end, skipped(STEP_RUNNING));
}

#[test]
fn pstack_sync_waits_for_its_start_hour() {
    let mut sync = ProjectHook::with_args(PSTACK_SYNC, |args| args[START_HOUR_ARG] = json!(NINE));

    let early = sync.fire(scheduled(), idle_since(AT), clock(0));
    let started = sync.fire(scheduled(), idle_since(AT), clock(HALF_HOUR_MS));

    assert_eq!(early.end, skipped(BEFORE_NINE));
    assert!(early.quiet(), "{:?}", early.requests);
    assert_eq!(started.goals().len(), 1, "{:?}", started.requests);
}

#[test]
fn pstack_sync_starts_no_run_without_autopilot() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);

    let fired = sync.fire(scheduled(), idle(), clock(0));
    let again = sync.fire(scheduled(), idle(), clock(0));

    assert_eq!(fired.notices(), [NO_AUTOPILOT_NOTICE]);
    assert!(fired.goals().is_empty());
    assert!(again.quiet(), "{:?}", again.requests);
}

#[test]
fn pstack_sync_sets_a_goal_for_each_step_then_asks_to_land() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);

    let landing = through_every_step(&mut sync);
    let landed = sync.fire(
        replied(PSTACK_SYNC, &landing.fire_id, LANDED),
        session(SessionStatus::Idle, true),
        clock(0),
    );
    let next_check = sync.fire(scheduled(), idle_since(AT), clock(HALF_HOUR_MS));

    let [request] = landing.message_requests()[..] else {
        panic!("one landing request: {:?}", landing.requests);
    };
    assert!(request.text.starts_with(LAND_LEAD), "{}", request.text);
    for safeguard in LAND_SAFEGUARDS {
        assert!(
            request.text.contains(safeguard),
            "{safeguard} missing from {}",
            request.text
        );
    }
    assert_eq!(request.delivery, DeliveryMode::Settled);
    assert_eq!(request.expires, Some(ONE_HOUR));
    assert!(landing.goals().is_empty());
    assert_eq!(landed.end, FiringEnd::Completed);
    assert_eq!(landed.notices(), [LANDED_NOTICE]);
    assert_eq!(sync.state.get("step"), None);
    assert_eq!(next_check.end, skipped(RUN_DONE));
}

#[test_case(LAND_WAIT, Some(LAND_BUSY), &[]; "a_busy_main_checkout_waits")]
#[test_case(LAND_NOTHING_TO_REVIEW, None, &[NOTHING_NOTICE]; "nothing_to_land_with_findings")]
#[test_case(LAND_FAILED, None, &[FAILED_NOTICE]; "a_failed_landing_halts")]
fn pstack_sync_reads_the_landing_reply(reply: &str, skip: Option<&str>, notices: &[&str]) {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let landing = through_every_step(&mut sync);

    let fired = sync.fire(
        replied(PSTACK_SYNC, &landing.fire_id, reply),
        session(SessionStatus::Idle, true),
        clock(0),
    );

    assert_eq!(fired.end, skip.map_or(FiringEnd::Completed, skipped));
    assert_eq!(fired.notices(), notices);
    assert!(fired.messages().is_empty() && fired.goals().is_empty());
}

#[test]
fn pstack_sync_merges_again_after_a_stale_landing_then_validates() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let landing = through_every_step(&mut sync);

    let resync = sync.fire(
        replied(PSTACK_SYNC, &landing.fire_id, LAND_STALE),
        session(SessionStatus::Idle, true),
        clock(0),
    );
    let [(condition, _)] = resync.goals()[..] else {
        panic!("a sync goal: {:?}", resync.requests);
    };
    let condition = condition.to_owned();
    let validate = sync.fire(
        goal_met(&condition),
        session(SessionStatus::Idle, true),
        clock(0),
    );

    assert!(
        condition.starts_with(&format!("{RUN}{STEP_SYNC}")),
        "{condition}"
    );
    let [(next, _)] = validate.goals()[..] else {
        panic!("a validate goal: {:?}", validate.requests);
    };
    assert!(next.starts_with(&format!("{RUN}{STEP_VALIDATE}")), "{next}");
}

#[test_case(0; "the_first_request")]
#[test_case(1; "the_second_request")]
fn pstack_sync_asks_to_land_again_after_an_hour_and_reads_either_reply(answered: usize) {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let first = through_every_step(&mut sync);

    let waiting = sync.fire(scheduled(), idle_since(AT), clock(HALF_HOUR_MS));
    let second = sync.fire(scheduled(), idle_since(AT), clock(HOUR_MS));
    let asks = [&first.fire_id, &second.fire_id];
    let landed = sync.fire(
        replied(PSTACK_SYNC, asks[answered], LANDED),
        session(SessionStatus::Idle, true),
        clock(HOUR_MS),
    );

    assert_eq!(waiting.end, skipped(LAND_IN_PROGRESS));
    let [(text, _)] = second.messages()[..] else {
        panic!("a second landing request: {:?}", second.requests);
    };
    assert!(text.starts_with(LAND_LEAD), "{text}");
    assert_eq!(landed.notices(), [LANDED_NOTICE]);
}

#[test]
fn pstack_sync_waits_while_its_landing_turn_runs() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    through_every_step(&mut sync);

    let fired = sync.fire(
        scheduled(),
        session(SessionStatus::Working, true),
        clock(2 * HOUR_MS),
    );

    assert_eq!(fired.end, skipped(LAND_IN_PROGRESS));
}

#[test]
fn pstack_sync_stops_after_its_landing_requests_go_unanswered() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    through_every_step(&mut sync);
    for hour in 1..MAX_LAND_ASKS {
        let asked = sync.fire(scheduled(), idle_since(AT), clock(hour * HOUR_MS));
        assert_eq!(asked.messages().len(), 1, "{:?}", asked.requests);
    }

    let stopped = sync.fire(scheduled(), idle_since(AT), clock(MAX_LAND_ASKS * HOUR_MS));
    let halted = sync.fire(
        scheduled(),
        idle_since(AT),
        clock((MAX_LAND_ASKS + 1) * HOUR_MS),
    );

    assert_eq!(stopped.notices(), [UNANSWERED_NOTICE]);
    assert!(stopped.messages().is_empty(), "{:?}", stopped.requests);
    assert_eq!(halted.end, skipped(HALTED));
}

#[test]
fn pstack_sync_tells_once_that_main_stayed_busy() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let landing = through_every_step(&mut sync);
    sync.fire(
        replied(PSTACK_SYNC, &landing.fire_id, LAND_WAIT),
        session(SessionStatus::Idle, true),
        clock(0),
    );

    let asked = sync.fire(scheduled(), idle_since(AT), clock(HALF_HOUR_MS));
    sync.fire(
        replied(PSTACK_SYNC, &asked.fire_id, LAND_WAIT),
        session(SessionStatus::Idle, true),
        clock(HALF_HOUR_MS),
    );
    let noticed = sync.fire(scheduled(), idle_since(AT), clock(13 * HOUR_MS));
    let again = sync.fire(scheduled(), idle_since(AT), clock(14 * HOUR_MS));

    assert!(asked.notices().is_empty(), "{:?}", asked.requests);
    assert_eq!(noticed.notices(), [LAND_WAIT_NOTICE]);
    assert_eq!(noticed.messages().len(), 1, "{:?}", noticed.requests);
    assert!(again.notices().is_empty(), "{:?}", again.requests);
    assert_eq!(again.messages().len(), 1, "{:?}", again.requests);
}

#[test]
fn pstack_sync_tells_once_that_a_step_may_be_looping() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let condition = scheduled_run(&mut sync);

    let noticed = sync.fire(scheduled(), working_on(&condition), clock(7 * HOUR_MS));
    let again = sync.fire(
        scheduled(),
        working_on(&condition),
        clock(7 * HOUR_MS + HALF_HOUR_MS),
    );

    assert_eq!(noticed.notices(), [LOOPING_NOTICE]);
    assert_eq!(again.end, skipped(STEP_RUNNING));
}

#[test]
fn pstack_sync_waits_on_a_goal_whose_request_is_still_queued() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    scheduled_run(&mut sync);
    let long_idle = || idle_since(AT - 3 * HOUR_S);

    let queued = sync.fire(scheduled(), long_idle(), clock(3 * HOUR_MS));
    let noticed = sync.fire(scheduled(), long_idle(), clock(7 * HOUR_MS));

    assert_eq!(queued.end, skipped(STEP_QUEUED));
    assert!(queued.quiet(), "{:?}", queued.requests);
    assert_eq!(noticed.notices(), [UNSTARTED_NOTICE]);
}

#[test]
fn pstack_sync_stops_when_a_goal_it_saw_open_is_gone() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let condition = scheduled_run(&mut sync);
    sync.fire(scheduled(), working_on(&condition), clock(HOUR_MS));

    let stopped = sync.fire(scheduled(), idle_since(AT + HOUR_S), clock(4 * HOUR_MS));
    let halted = sync.fire(scheduled(), idle_since(AT + HOUR_S), clock(5 * HOUR_MS));

    assert_eq!(stopped.notices(), [GONE_NOTICE]);
    assert_eq!(halted.end, skipped(HALTED));
}

#[test]
fn pstack_sync_tells_once_that_a_step_stalled_and_keeps_its_goal() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let condition = scheduled_run(&mut sync);

    let stalled = sync.fire(
        goal_finished(&condition, GoalVerdict::Stalled),
        working_on(&condition),
        clock(HOUR_MS),
    );
    let again = sync.fire(
        goal_finished(&condition, GoalVerdict::Stalled),
        working_on(&condition),
        clock(2 * HOUR_MS),
    );
    let met = sync.fire(goal_met(&condition), idle_since(AT), clock(3 * HOUR_MS));

    assert_eq!(stalled.notices(), [STALLED_NOTICE]);
    assert_eq!(again.end, skipped(ALREADY_STUCK));
    let [(next, _)] = met.goals()[..] else {
        panic!("the pull step's goal: {:?}", met.requests);
    };
    assert!(next.starts_with(&format!("{RUN}{STEP_PULL}")), "{next}");
}

#[test_case(GoalVerdict::Impossible, IMPOSSIBLE_NOTICE; "impossible")]
#[test_case(GoalVerdict::Cleared, CLEARED_NOTICE; "cleared")]
fn pstack_sync_halts_when_a_step_goal_ends_unmet(verdict: GoalVerdict, notice: &str) {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let condition = scheduled_run(&mut sync);

    let ended = sync.fire(
        goal_finished(&condition, verdict),
        idle_since(AT),
        clock(HOUR_MS),
    );
    let halted = sync.fire(scheduled(), idle_since(AT), clock(2 * HOUR_MS));
    let rearmed = sync.fire(
        armed(ArmedReason::Manual),
        idle_since(AT),
        clock(2 * HOUR_MS),
    );

    assert_eq!(ended.notices(), [notice]);
    assert!(ended.goals().is_empty());
    assert_eq!(halted.end, skipped(HALTED));
    let [(retry, _)] = rearmed.goals()[..] else {
        panic!("the sync step again: {:?}", rearmed.requests);
    };
    assert_eq!(retry, condition);
}

#[test_case(ArmedReason::Resume, ARMED_ON_RESUME; "resume")]
#[test_case(ArmedReason::Unpaused, ARMED_ON_UNPAUSE; "unpaused")]
fn pstack_sync_asks_to_land_at_the_next_check_after_it_is_armed_again(
    reason: ArmedReason,
    skip: &str,
) {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let landing = through_every_step(&mut sync);

    let rearmed = sync.fire(armed(reason), idle_since(AT), clock(HALF_HOUR_MS));
    let asked = sync.fire(scheduled(), idle_since(AT), clock(HALF_HOUR_MS));
    let landed = sync.fire(
        replied(PSTACK_SYNC, &landing.fire_id, LANDED),
        session(SessionStatus::Idle, true),
        clock(HALF_HOUR_MS),
    );

    assert_eq!(rearmed.end, skipped(skip));
    assert!(rearmed.quiet(), "{:?}", rearmed.requests);
    assert_eq!(asked.messages().len(), 1, "{:?}", asked.requests);
    assert_eq!(landed.notices(), [LANDED_NOTICE]);
}

#[test]
fn pstack_sync_asks_to_land_again_after_its_turn_hits_a_passing_error() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    let landing = through_every_step(&mut sync);

    let dropped = sync.fire(
        dropped(PSTACK_SYNC, &landing.fire_id),
        session(SessionStatus::Idle, true),
        clock(0),
    );
    let asked = sync.fire(scheduled(), idle_since(AT), clock(HALF_HOUR_MS));

    assert_eq!(dropped.end, skipped(LAND_PASSING));
    assert!(dropped.quiet(), "{:?}", dropped.requests);
    assert_eq!(asked.messages().len(), 1, "{:?}", asked.requests);
}

#[test_case(started_by(PSTACK_SYNC, UNRELATED_FIRE); "an_unrelated_hook_turn")]
#[test_case(StartedBy::User; "a_user_turn")]
fn pstack_sync_reads_no_landing_reply_from_a_turn_it_did_not_ask_for(starter: StartedBy) {
    let mut sync = ProjectHook::load(PSTACK_SYNC);
    through_every_step(&mut sync);

    let fired = sync.fire(
        turn_ended(starter, TurnOutcome::Completed, None, LANDED),
        session(SessionStatus::Idle, true),
        clock(0),
    );

    assert_eq!(fired.end, skipped(NOT_LANDING));
    assert!(fired.quiet(), "{:?}", fired.requests);
    assert_eq!(sync.state["step"], json!("land"));
}

/// The delivery the session takes once the runtime queued one, or `None` when a limit holds it.
async fn next_claim(fixture: &HookFixture, handle: &HookHandle) -> Option<OutboxClaim> {
    until(handle, |state| {
        state
            .outbox
            .iter()
            .any(|item| item.wait != Some(WaitReason::FiringUnfinished))
    })
    .await;
    let gate = DeliveryGate {
        mode: DeliveryMode::Settled,
        settled: true,
        prompt_queued: false,
        modal_open: false,
        peers_first: false,
        now: fixture.clock().now_ms(),
    };
    handle.claim(gate).await.expect(CLAIM_ANSWERED)
}

/// A turn of the session ended, as its frontend reports it.
fn ran(handle: &HookHandle, started_by: StartedBy, reply: &str) {
    handle.signal(SessionSignal::Busy {
        blockers: vec![SettleBlocker::Busy],
    });
    handle.signal(SessionSignal::Settled(Box::new(idle_detail(
        started_by,
        TurnOutcome::Completed,
        None,
        reply,
    ))));
}

#[test]
fn pstack_sync_runs_day_after_day_under_the_default_unattended_cap() {
    const DAYS: u32 = 5;
    const TURNS_PER_GOAL: usize = 5;
    smol::block_on(async {
        let fixture = HookFixture::default();
        let (spec, args) = documented_arming(PSTACK_SYNC, |_| {});
        fixture.register(PSTACK_SYNC, spec);
        let runtime = fixture.spawn(&[]).await;
        let handle = runtime.handle();
        handle.signal(SessionSignal::Facts(Box::new(session(
            SessionStatus::Idle,
            true,
        ))));
        fixture
            .arm_with(&handle, PSTACK_SYNC, Some(Value::Object(args)))
            .await;

        for day in 1..=DAYS {
            if day > 1 {
                fixture.clock().advance(ONE_DAY);
            }
            for step in [STEP_SYNC, STEP_PULL, STEP_TRANSLATE, STEP_VALIDATE] {
                let claim = next_claim(&fixture, &handle).await;
                let goal = claim.and_then(|claim| claim.goal).unwrap_or_else(|| {
                    panic!(
                        "{STEP_HELD} on day {day}, {step}: {:?}",
                        handle.state().outbox
                    )
                });
                assert!(goal.condition.contains(step), "{}", goal.condition);
                for _ in 0..TURNS_PER_GOAL {
                    ran(&handle, StartedBy::Goal, "");
                }
                handle.signal(SessionSignal::GoalFinished(Box::new(goal_detail(
                    &goal.condition,
                    GoalVerdict::Met,
                ))));
            }
            let landing = next_claim(&fixture, &handle).await.unwrap_or_else(|| {
                panic!("{LANDING_HELD} on day {day}: {:?}", handle.state().outbox)
            });
            assert!(landing.text.starts_with(LAND_REQUEST), "{}", landing.text);
            ran(&handle, started_by(PSTACK_SYNC, &landing.fire_id), LANDED);
            until(&handle, |state| {
                state
                    .find(PSTACK_SYNC)
                    .and_then(|hook| hook.last_firing.as_ref())
                    .is_some_and(|firing| {
                        firing.trigger == TriggerKind::Idle
                            && firing.status == FiringStatus::Completed
                    })
            })
            .await;
        }

        assert!(handle.state().session.controls.unattended.count <= 1);
        runtime.shutdown().await;
    });
}
