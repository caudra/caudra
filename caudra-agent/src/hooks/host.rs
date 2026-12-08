//! The bridge between a firing's thread and the runtime. The engine calls the host one request
//! at a time on the firing's thread; `admit` and `act` cross to the runtime's actor and block
//! until it answers, while `interrupted` and `now_ms` answer on the spot. The actor never waits
//! on a firing, so a firing whose actor is gone ends as shut down. Each source firing journals
//! its JavaScript run under its fire id; a prompt firing runs no isolate and queues its prompt.

use std::any::Any;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::thread;

use caudra_decision::DecisionError;
use caudra_hooks::engine::{
    Discard, ErrorKind, Firing, FiringEnd, FiringError, FiringOutcome, Program, StopKind,
    run_firing,
};
use caudra_hooks::event::Event;
use caudra_hooks::host::{
    ActionReply, ActionRequest, CallSite, DecisionKind, Failure, FailureKind, GitCompare, HookHost,
    HostError, HostResult, Interruption, MessageRequest,
};
use caudra_hooks::limits::LimitRefusal;
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionDatabase;
use serde_json::{Map, Value, json};
use tracing::warn;
use workcell_js_runtime::{Journal, StartRecord, StopHandle};

use super::authorization::HookRules;
use super::clock::Clock;
use super::entry::HookEntry;
use super::git;
use super::handle::Command;
use crate::cancel::CancelToken;
use crate::decisions::DecisionContext;
use crate::decisions::script::{self, CallError};
use crate::script_journal::{ScriptJournalError, StoredJournal};

pub(super) const THREAD_NAME: &str = "hook-firing";
/// Opens the error of a firing whose host side panicked.
pub const HOST_PANICKED: &str = "the hook host panicked";
const UNKNOWN_PANIC: &str = "unknown panic";
/// What `decide` and `rerank` throw in a session without a decision engine.
pub const NO_ENGINE: &str =
    "this session has no decision engine: choose one with `caudra auth login --decision`";
pub const ENGINE_BUSY: &str = "the decision engine's rate limit or quota is spent";
const TOO_MANY_REQUESTS: u16 = 429;
const HOOK_META: &str = "hook";
const FIRE_META: &str = "fire_id";

/// Why a running firing must stop. The first reason set wins. The firing reads it before each
/// request, and a script that computes stops at its next interrupt poll.
#[derive(Default)]
pub(super) struct Stop {
    reason: OnceLock<Interruption>,
    script: OnceLock<StopHandle>,
}

/// What a firing thread runs: the armed hook and its type-checked handler, its event, the state
/// and args it loaded, and where its run is journaled.
pub(super) struct FiringJob {
    /// `None` for a prompt hook.
    pub(super) program: Option<Arc<Program>>,
    pub(super) entry: Arc<HookEntry>,
    pub(super) event: Event,
    pub(super) state: Value,
    pub(super) args: Arc<Map<String, Value>>,
    pub(super) state_dir: StateDir,
    pub(super) session_id: SessionId,
}

pub(super) struct FiringHost {
    pub(super) cwd: PathBuf,
    pub(super) fire_id: String,
    pub(super) commands: flume::Sender<Command>,
    pub(super) stop: Arc<Stop>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) hook: String,
    /// The session's rules, which hold its decision engine.
    pub(super) rules: Option<Arc<dyn HookRules>>,
    #[cfg(test)]
    pub(super) hold: Option<Hold>,
}

/// Holds every `log` request until the test releases it, so a firing stays running on cue.
#[cfg(test)]
#[derive(Clone)]
pub(super) struct Hold {
    pub(super) entered: flume::Sender<String>,
    pub(super) release: flume::Receiver<()>,
}

/// Runs the firing on its own thread and reports its outcome to the actor, even when the host
/// side panics, so the firing never holds its slot past its thread.
pub(super) fn spawn_firing(job: FiringJob, host: FiringHost) -> io::Result<()> {
    thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || {
            let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                let Some(program) = &job.program else {
                    return run_prompt(&job.entry, &host);
                };
                let firing = Firing {
                    program,
                    event: &job.event,
                    state: &job.state,
                    args: &job.args,
                    host: &host,
                };
                let start_unix_ms = u64::try_from(host.now_ms()).unwrap_or_default();
                let start = program.start_record(fastrand::u64(..), start_unix_ms);
                match begin_journal(&job, &host.fire_id, start.clone()) {
                    Ok((sink, journal)) => run_firing(firing, journal, sink),
                    Err(error) => {
                        warn!(
                            fire_id = host.fire_id,
                            hook = job.entry.meta.name,
                            %error,
                            "hook firing runs unjournaled"
                        );
                        run_firing(firing, Journal::new(start), Discard)
                    }
                }
            }))
            .unwrap_or_else(|payload| {
                let detail = panic_detail(payload.as_ref());
                warn!(
                    fire_id = host.fire_id,
                    hook = job.entry.meta.name,
                    detail,
                    "hook firing panicked on the host side"
                );
                stopped_internally(format!("{HOST_PANICKED}: {detail}"))
            });
            let _ = host.commands.send(Command::Finished {
                fire_id: host.fire_id.clone(),
                outcome,
            });
        })
        .map(drop)
}

/// The firing's journal, under its fire id. An earlier attempt's journal under the same id goes.
fn begin_journal(
    job: &FiringJob,
    fire_id: &str,
    start: StartRecord,
) -> Result<(StoredJournal, Journal), ScriptJournalError> {
    let database = SessionDatabase::open(&job.state_dir)?;
    database.delete_script_run(fire_id)?;
    StoredJournal::begin(
        database,
        fire_id.to_owned(),
        job.session_id,
        Some(job.entry.meta.name.clone()),
        None,
        start,
    )
}

fn panic_detail(payload: &(dyn Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied())
        .unwrap_or(UNKNOWN_PANIC)
}

/// A firing cut off where the engine could not report its own end: nothing commits, and
/// whether it was charged is unknown, so it reads as uncharged.
fn stopped_internally(message: String) -> FiringOutcome {
    FiringOutcome {
        end: FiringEnd::Stopped(unplaced(ErrorKind::Stop(StopKind::Internal), message)),
        state: None,
        polls: 0,
        charged: false,
        actions: 0,
        logs: 0,
    }
}

/// A prompt hook's firing: once admitted, it queues its prompt as a `next` message.
fn run_prompt(entry: &HookEntry, host: &FiringHost) -> FiringOutcome {
    let admitted = host.admit();
    let end = match &admitted {
        Err(refusal) => FiringEnd::Limited(refusal.clone()),
        Ok(()) => prompt_end(host.act(
            CallSite {
                seq: 0,
                line: None,
                column: None,
            },
            ActionRequest::Message(MessageRequest {
                text: entry.spec.action.text().to_owned(),
                attach: None,
                delivery: entry.spec.delivery.unwrap_or_default(),
                expires: None,
            }),
        )),
    };
    FiringOutcome {
        end,
        state: None,
        polls: 0,
        charged: admitted.is_ok(),
        actions: u32::from(admitted.is_ok()),
        logs: 0,
    }
}

fn prompt_end(acted: HostResult<ActionReply>) -> FiringEnd {
    match acted {
        Ok(_) => FiringEnd::Completed,
        Err(HostError::Interrupted(interruption)) => FiringEnd::Interrupted(interruption),
        Err(HostError::Failure(failure)) => {
            FiringEnd::Failed(unplaced(ErrorKind::Failure(failure.kind), failure.message))
        }
        Err(HostError::Refused(message)) => {
            FiringEnd::Stopped(unplaced(ErrorKind::Stop(StopKind::Refused), message))
        }
    }
}

/// An error with no source line, which only a handler has.
fn unplaced(kind: ErrorKind, message: String) -> FiringError {
    FiringError {
        kind,
        message,
        line: None,
        column: None,
    }
}

impl Stop {
    pub(super) fn set(&self, reason: Interruption) {
        if self.reason.set(reason).is_ok()
            && let Some(script) = self.script.get()
        {
            script.stop();
        }
    }

    /// Stops the script through `script` once a reason is set, at once when one already is.
    fn watch(&self, script: StopHandle) {
        let script = self.script.get_or_init(|| script);
        if self.get().is_some() {
            script.stop();
        }
    }

    pub(super) fn get(&self) -> Option<Interruption> {
        self.reason.get().copied()
    }
}

impl HookHost for FiringHost {
    fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    fn git_compare(&self, base: &str) -> Result<Option<GitCompare>, Failure> {
        git::compare(self.cwd.clone(), base)
    }

    /// Asks no permission: the answers change nothing and hold none of what was judged.
    fn decide(&self, kind: DecisionKind, arguments: Map<String, Value>) -> Result<Value, Failure> {
        let decisions = self
            .rules
            .as_ref()
            .and_then(|rules| rules.decisions())
            .filter(|decisions| decisions.endpoint().is_some())
            .ok_or_else(|| Failure::new(FailureKind::Unavailable, NO_ENGINE))?;
        let context = self
            .rules
            .as_ref()
            .map_or_else(DecisionContext::default, |rules| {
                rules.decision_context(json!({ HOOK_META: self.hook, FIRE_META: self.fire_id }))
            });
        let cancel = CancelToken::none();
        let answered = smol::block_on(async {
            match kind {
                DecisionKind::Decide => {
                    let request = script::decide_request(&arguments)?;
                    script::decide(&decisions, &context, &request, &cancel).await
                }
                DecisionKind::Rerank => {
                    let request = script::rerank_request(&arguments)?;
                    script::rerank(&decisions, &context, &request, &cancel).await
                }
            }
        });
        answered.map_err(decision_failure)
    }

    fn interrupted(&self) -> Option<Interruption> {
        self.stop.get()
    }

    fn watch(&self, script: StopHandle) {
        self.stop.watch(script);
    }

    /// Without an actor the firing is charged; its first request then ends it as shut down.
    fn admit(&self) -> Result<(), LimitRefusal> {
        let (reply, answer) = flume::bounded(1);
        let admit = Command::Admit {
            fire_id: self.fire_id.clone(),
            reply,
        };
        if self.commands.send(admit).is_err() {
            return Ok(());
        }
        answer.recv().unwrap_or(Ok(()))
    }

    fn act(&self, site: CallSite, request: ActionRequest) -> HostResult<ActionReply> {
        #[cfg(test)]
        self.hold(&request);
        let (reply, answer) = flume::bounded(1);
        self.commands
            .send(Command::Act {
                fire_id: self.fire_id.clone(),
                site,
                request,
                reply,
            })
            .map_err(|_| shut_down())?;
        answer.recv().unwrap_or_else(|_| Err(shut_down()))
    }
}

#[cfg(test)]
impl FiringHost {
    fn hold(&self, request: &ActionRequest) {
        if let (Some(hold), ActionRequest::Log { .. }) = (&self.hold, request) {
            let _ = hold.entered.send(self.fire_id.clone());
            let _ = hold.release.recv();
        }
    }
}

/// A call that got no answer, as the script catches it: its arguments' fault, or the engine's,
/// named by what went wrong.
fn decision_failure(error: CallError) -> Failure {
    match error {
        CallError::Type(message) | CallError::Value(message) => {
            Failure::new(FailureKind::InvalidArgument, message)
        }
        CallError::Failed {
            engine: Some(DecisionError::Http { status, .. }),
            ..
        } if status == TOO_MANY_REQUESTS => Failure::new(FailureKind::RateLimited, ENGINE_BUSY),
        CallError::Failed { message, .. } => Failure::new(FailureKind::Unavailable, message),
    }
}

pub(super) fn shut_down() -> HostError {
    HostError::Interrupted(Interruption::Shutdown)
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;
    use crate::hooks::clock::SystemClock;

    const FIRE_ID: &str = "fire-1";
    const HOOK: &str = "triage";
    const BAD_ARGUMENT: &str = "bad";

    fn host() -> FiringHost {
        FiringHost {
            cwd: PathBuf::new(),
            fire_id: FIRE_ID.to_owned(),
            commands: flume::unbounded().0,
            stop: Arc::default(),
            clock: Arc::new(SystemClock::new()),
            hook: HOOK.to_owned(),
            rules: None,
            hold: None,
        }
    }

    #[test_case(DecisionKind::Decide ; "decide")]
    #[test_case(DecisionKind::Rerank ; "rerank")]
    fn a_session_without_an_engine_fails_catchably(kind: DecisionKind) {
        let failure = host().decide(kind, Map::new()).unwrap_err();

        assert_eq!(failure, Failure::new(FailureKind::Unavailable, NO_ENGINE));
    }

    #[test_case(CallError::Value(BAD_ARGUMENT.to_owned()), FailureKind::InvalidArgument ; "a_malformed_call")]
    #[test_case(CallError::Failed { message: String::new(), engine: Some(DecisionError::Http { status: TOO_MANY_REQUESTS, retry_after: None, detail: None }) }, FailureKind::RateLimited ; "a_spent_quota")]
    #[test_case(CallError::Failed { message: String::new(), engine: Some(DecisionError::Unreachable) }, FailureKind::Unavailable ; "an_unreachable_engine")]
    fn a_failed_call_keeps_a_kind_the_script_knows(error: CallError, kind: FailureKind) {
        assert_eq!(decision_failure(error).kind, kind);
    }
}
