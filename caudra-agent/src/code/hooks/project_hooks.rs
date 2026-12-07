//! The repository's own hooks under `.caudra/hooks/`, armed with the `hooks.arm` call each
//! header documents and fired against the real engine with a scripted session and worktree.

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;

use caudra_hooks::engine::{Discard, Firing, FiringEnd, Program, run_firing};
use caudra_hooks::event::{
    ArmedReason, AutopilotView, Event, EventDetail, GoalFinishedDetail, GoalVerdict, IdleDetail,
    SessionStatus, SessionView, StartedBy, TurnOutcome, WorkView,
};
use caudra_hooks::host::{
    ActionReply, ActionRequest, CallSite, DeliveryMode, Failure, FailureKind, GitCompare,
    GitOperation, GoalSet, HookHost, HostResult, Interruption,
};
use caudra_hooks::limits::LimitRefusal;
use caudra_hooks::spec::{HookAction, HookSpec};
use caudra_hooks::untrusted::Untrusted;
use serde_json::{Map, Value, json};
use test_case::test_case;
use workcell_js_runtime::Journal;

use super::{Action, Arming, NewHook, SPEC, TIMEZONE_FIELD, parse_arming};

const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const HOOKS_DIR: &str = ".caudra/hooks";
const SOURCE_EXTENSION: &str = "ts";
const COMMENT: &str = "//";
const ARM_OPEN: &str = "await hooks.arm(";
const ARM_CLOSE: &str = ");";
const UTC: &str = "UTC";
const SEED: u64 = 7;
/// 2026-10-05T08:30:00Z.
const NOW_MS: i64 = 1_791_189_000_000;
const AT: i64 = NOW_MS / 1000;
const HOUR_MS: i64 = 3_600_000;
const SESSION_ID: &str = "session-1";
const TITLE: &str = "Worktree";
const BUILD: &str = "build";
const BRANCH: &str = "feature";
const HEAD: &str = "1111111111111111111111111111111111111111";
const BASE_HEAD: &str = "2222222222222222222222222222222222222222";
const NEW_BASE_HEAD: &str = "3333333333333333333333333333333333333333";
const MUST_READ: &str = "the project hook is readable";
const MUST_DOCUMENT: &str = "the header documents its hooks.arm call as JSON";
const MUST_ARM: &str = "the documented call arms";
const MUST_CHECK: &str = "the hook type-checks";
const AFTER_EPOCH: &str = "the scripted clock is after 1970";

const SYNC_MAIN: &str = "sync-main";
const SYNC_CURRENT: &str = "current with main";
const SYNC_ON_BASE: &str = "this checkout has the base checked out";
const SYNC_DETACHED: &str = "HEAD is detached";
const SYNC_MERGING: &str = "a git merge is in progress";
const SYNC_MISSING: &str = "no repository or local base branch";
const SYNC_UNAVAILABLE: &str = "git comparison failed: unavailable";
const SYNC_ASKED: &str = "already asked for this base commit within the last hour";
const SYNC_NUDGED: &str = "already added a sync todo for this base commit";
const SYNC_BLOCKED: &str = "blocked on this base commit";
const SYNC_IDLE_LEAD: &str = "Sync this worktree with main: 1 commits arrived (now 2222222222222222222222222222222222222222).";
const SYNC_GUIDE_LEAD: &str = "main gained 1 commits (now 2222222222222222222222222222222222222222). Add the todo `Sync with main` right after your current item";
const SYNC_BLOCKED_REPLY: &str = "Both sides rewrote the parser.\nSYNC-MAIN: BLOCKED";
const SYNC_BLOCKED_NOTICE: &str = "sync-main is blocked on main at 2222222222222222222222222222222222222222. The transcript says what a person must decide. Arm sync-main again after resolving it.";
const SYNC_WAIT_REPLY: &str = "A subagent is still running.\nSYNC-MAIN: WAIT";
const SYNC_WAIT_NOTICE: &str = "sync-main has waited 12 hours for a safe point to sync with main at 2222222222222222222222222222222222222222. Check the session's current work.";
const SYNC_POLICY: [&str; 6] = [
    "Work only at a safe point.",
    "git log --reverse --format=fuller HEAD..main",
    "git merge-tree --write-tree HEAD main",
    "Never rebase, push, or touch the main checkout",
    "Run `make check`",
    "SYNC-MAIN: DONE, SYNC-MAIN: WAIT, or SYNC-MAIN: BLOCKED",
];

const PSTACK_SYNC: &str = "pstack-sync";
const MAIN_WORKTREE_ARG: &str = "main_worktree";
const RUN: &str = "pstack-sync run 2026-10-05, ";
const STEP_SYNC: &str = "step 1 of 4, sync:";
const STEP_PULL: &str = "step 2 of 4, pull:";
const STEP_TRANSLATE: &str = "step 3 of 4, translate:";
const STEP_VALIDATE: &str = "step 4 of 4, validate:";
const CONTINUATION_LIMIT: u32 = 40;
const LAND_LEAD: &str = "Land the pstack-sync run 2026-10-05 on local main.";
const LANDED: &str = "Fast-forwarded main.\nPSTACK-SYNC LAND: DONE";
const LANDED_NOTICE: &str = "pstack-sync landed the 2026-10-05 pstack update on main. Report: target/pstack-sync/2026-10-05.md in the pstack-sync worktree.";
const LAND_WAIT: &str = "The main checkout has changes.\nPSTACK-SYNC LAND: WAIT";
const LAND_BUSY: &str = "the main checkout is busy, the next check asks again";
const LAND_NOTHING_TO_REVIEW: &str = "PSTACK-SYNC REVIEW\nPSTACK-SYNC LAND: NOTHING";
const NOTHING_NOTICE: &str = "pstack-sync found nothing to land on 2026-10-05, and some findings need a person: see target/pstack-sync/2026-10-05.md in the pstack-sync worktree.";
const LAND_FAILED: &str = "PSTACK-SYNC LAND: FAILED, not a fast-forward";
const FAILED_NOTICE: &str = "pstack-sync could not land the 2026-10-05 run. The transcript says why. Arm pstack-sync again to retry.";
const LAND_STALE: &str = "main moved.\nPSTACK-SYNC LAND: STALE";
const NO_AUTOPILOT_NOTICE: &str =
    "pstack-sync cannot start today's run: autopilot is not engaged, run /autopilot.";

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

struct Fired {
    fire_id: String,
    end: FiringEnd,
    requests: Vec<ActionRequest>,
}

impl Fired {
    fn messages(&self) -> Vec<(&str, DeliveryMode)> {
        self.requests
            .iter()
            .filter_map(|request| match request {
                ActionRequest::Message(message) => Some((message.text.as_str(), message.delivery)),
                _ => None,
            })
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

    /// Arms `name` with its documented call, changed by `edit`, in UTC so the clock is fixed.
    fn armed(name: &str, edit: impl FnOnce(&mut Value)) -> Result<Self, String> {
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
        let program =
            smol::block_on(Program::check_spec(&spec)).map_err(|error| error.to_string())?;
        Ok(Self {
            program,
            args,
            state: json!({}),
            firings: 0,
        })
    }

    fn fire(&mut self, detail: EventDetail, session: SessionView, host: ScriptedHost) -> Fired {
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

fn scheduled() -> EventDetail {
    EventDetail::Schedule {
        scheduled_for: AT,
        late_by_s: 0,
    }
}

fn armed(reason: ArmedReason) -> EventDetail {
    EventDetail::Armed { reason }
}

/// The end of the turn that `fire_id` of `hook` started, with its final `reply`.
fn replied(hook: &str, fire_id: &str, reply: &str) -> EventDetail {
    EventDetail::Idle(IdleDetail {
        outcome: TurnOutcome::Completed,
        error_kind: None,
        error: None,
        started_by: StartedBy::Hook {
            hook: hook.to_owned(),
            fire_id: fire_id.to_owned(),
        },
        hooks: vec![hook.to_owned()],
        runs: 1,
        busy_s: 60,
        cost: None,
        work: Vec::new(),
        last_response: Untrusted::text(reply),
    })
}

fn goal_met(condition: &str) -> EventDetail {
    EventDetail::GoalFinished(GoalFinishedDetail {
        verdict: GoalVerdict::Met,
        condition: condition.to_owned(),
        reason: Untrusted::text(""),
        evaluations: 1,
        duration_s: 600,
        cost: None,
        autopilot: true,
    })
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

#[test_case(worktree(Some(BRANCH), 0, None, BASE_HEAD), SYNC_CURRENT; "current")]
#[test_case(worktree(Some("main"), 1, None, BASE_HEAD), SYNC_ON_BASE; "base_checked_out")]
#[test_case(worktree(None, 1, None, BASE_HEAD), SYNC_DETACHED; "detached")]
#[test_case(worktree(Some(BRANCH), 1, Some(GitOperation::Merge), BASE_HEAD), SYNC_MERGING; "merge_in_progress")]
#[test_case(host(Ok(None)), SYNC_MISSING; "no_repository")]
#[test_case(host(Err(Failure::new(FailureKind::Unavailable, SYNC_MISSING))), SYNC_UNAVAILABLE; "comparison_unavailable")]
fn sync_main_spends_no_turn_while_nothing_needs_a_sync(host: ScriptedHost, reason: &str) {
    let mut sync = ProjectHook::load(SYNC_MAIN);

    let fired = sync.fire(scheduled(), session(SessionStatus::Idle, false), host);

    assert_eq!(fired.end, skipped(reason));
    assert!(fired.quiet(), "{:?}", fired.requests);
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
    let moved = sync.fire(
        scheduled(),
        session(status, false),
        worktree(Some(BRANCH), 2, None, NEW_BASE_HEAD),
    );

    assert_eq!(first.end, FiringEnd::Completed);
    let [(text, sent)] = first.messages()[..] else {
        panic!("one message: {:?}", first.requests);
    };
    assert_eq!(sent, delivery);
    assert!(text.starts_with(lead), "{text}");
    for policy in SYNC_POLICY {
        assert!(text.contains(policy), "{policy} missing from {text}");
    }
    assert_eq!(again.end, skipped(repeat));
    assert!(again.quiet(), "{:?}", again.requests);
    assert_eq!(moved.messages().len(), 1, "{:?}", moved.requests);
}

#[test]
fn sync_main_reads_a_blocked_reply_and_waits_for_a_manual_arming() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), session(SessionStatus::Idle, false), behind());

    let blocked = sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_BLOCKED_REPLY),
        session(SessionStatus::Idle, false),
        behind(),
    );
    let later = sync.fire(scheduled(), session(SessionStatus::Idle, false), behind());
    let resumed = sync.fire(
        armed(ArmedReason::Resume),
        session(SessionStatus::Idle, false),
        behind(),
    );
    let rearmed = sync.fire(
        armed(ArmedReason::Manual),
        session(SessionStatus::Idle, false),
        behind(),
    );

    assert_eq!(blocked.end, FiringEnd::Completed);
    assert_eq!(blocked.notices(), [SYNC_BLOCKED_NOTICE]);
    assert!(blocked.messages().is_empty());
    assert_eq!(later.end, skipped(SYNC_BLOCKED));
    assert_eq!(resumed.end, skipped(SYNC_BLOCKED));
    assert_eq!(rearmed.messages().len(), 1, "{:?}", rearmed.requests);
}

#[test]
fn sync_main_notifies_once_after_waiting_for_a_safe_point() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    let asked = sync.fire(scheduled(), session(SessionStatus::Idle, false), behind());
    sync.fire(
        replied(SYNC_MAIN, &asked.fire_id, SYNC_WAIT_REPLY),
        session(SessionStatus::Idle, false),
        behind(),
    );
    let half_day = || ScriptedHost {
        now_ms: NOW_MS + 12 * HOUR_MS,
        ..behind()
    };

    let noticed = sync.fire(scheduled(), session(SessionStatus::Idle, false), half_day());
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
fn sync_main_forgets_its_requests_once_current() {
    let mut sync = ProjectHook::load(SYNC_MAIN);
    sync.fire(scheduled(), session(SessionStatus::Idle, false), behind());

    let current = sync.fire(
        scheduled(),
        session(SessionStatus::Idle, false),
        worktree(Some(BRANCH), 0, None, BASE_HEAD),
    );

    assert_eq!(current.end, skipped(SYNC_CURRENT));
    assert_eq!(sync.state, json!({}));
}

#[test]
fn pstack_sync_needs_its_paths_to_arm() {
    let refused = ProjectHook::armed(PSTACK_SYNC, |spec| {
        spec["args"] = json!({});
    });

    let Err(error) = refused else {
        panic!("arming without the paths must fail the type check");
    };
    assert!(error.contains(MAIN_WORKTREE_ARG), "{error}");
}

/// Runs pstack-sync from a manual arming through every step's goal to its landing request,
/// and hands back the landing firing.
fn through_every_step(sync: &mut ProjectHook) -> Fired {
    let mut fired = sync.fire(
        armed(ArmedReason::Manual),
        session(SessionStatus::Idle, true),
        host(Ok(None)),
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
        assert_eq!(limit, Some(CONTINUATION_LIMIT));
        let condition = condition.to_owned();
        fired = sync.fire(
            goal_met(&condition),
            session(SessionStatus::Idle, true),
            host(Ok(None)),
        );
    }
    fired
}

#[test]
fn pstack_sync_sets_a_goal_for_each_step_then_asks_to_land() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);

    let landing = through_every_step(&mut sync);
    let landed = sync.fire(
        replied(PSTACK_SYNC, &landing.fire_id, LANDED),
        session(SessionStatus::Idle, true),
        host(Ok(None)),
    );

    let [(text, delivery)] = landing.messages()[..] else {
        panic!("one landing request: {:?}", landing.requests);
    };
    assert!(text.starts_with(LAND_LEAD), "{text}");
    assert_eq!(delivery, DeliveryMode::Settled);
    assert!(landing.goals().is_empty());
    assert_eq!(landed.end, FiringEnd::Completed);
    assert_eq!(landed.notices(), [LANDED_NOTICE]);
    assert_eq!(sync.state.get("step"), None);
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
        host(Ok(None)),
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
        host(Ok(None)),
    );
    let [(condition, _)] = resync.goals()[..] else {
        panic!("a sync goal: {:?}", resync.requests);
    };
    let condition = condition.to_owned();
    let validate = sync.fire(
        goal_met(&condition),
        session(SessionStatus::Idle, true),
        host(Ok(None)),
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

#[test]
fn pstack_sync_starts_no_run_without_autopilot() {
    let mut sync = ProjectHook::load(PSTACK_SYNC);

    let fired = sync.fire(
        scheduled(),
        session(SessionStatus::Idle, false),
        host(Ok(None)),
    );
    let again = sync.fire(
        scheduled(),
        session(SessionStatus::Idle, false),
        host(Ok(None)),
    );

    assert_eq!(fired.notices(), [NO_AUTOPILOT_NOTICE]);
    assert!(fired.goals().is_empty());
    assert!(again.quiet(), "{:?}", again.requests);
}
