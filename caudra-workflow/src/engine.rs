//! Runs workflows as TypeScript on Workcell's JavaScript runtime, durably.
//!
//! A script is its `export const meta` header and an async function body. It is type checked
//! against [`declarations`] before a run starts, stripped to JavaScript, and run in a fresh guest
//! restored from one image of the prelude. Every host call is journaled before the host starts it
//! and every reply before the script sees it, so an attempt that ended for any reason resumes by
//! replaying the journal: settled calls are fed back, and calls still in flight start again.

use std::collections::VecDeque;
use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};

use async_lock::OnceCell;
use serde_json::Value;
use workcell_js_runtime::{
    CallId, Category, Checker, DurableError, DurableRun, Ending, Entry, HostCall, Image, Journal,
    JournalSink, Location, PhaseSink, Runtime, Settlement, SourceMap, StartRecord, State, Surface,
    Termination, source_digest,
};

use crate::host::{
    CAPABILITY_MODE_NAMES, CallKey, HostError, HostReply, MODEL_JOB_NAMES, WorkflowHost,
};
use crate::meta::{MetaError, WorkflowMeta, parse_script};
use crate::run::{EngineLimits, WorkflowOutcome};
use crate::script::{Halt, Session, Shared, SharedState, host_request, lock};

const PRELUDE: &str = include_str!("prelude.js");
const DECLARATIONS_TEMPLATE: &str = include_str!("workflow.d.ts");
const CAPABILITY_MODES_SLOT: &str = "{{CAPABILITY_MODES}}";
const MODEL_JOBS_SLOT: &str = "{{MODEL_JOBS}}";
const UNION_SEPARATOR: &str = " | ";
const BYTES_PER_MIB: usize = 1024 * 1024;
const NEVER_SETTLES: &str =
    "the workflow awaits a promise nothing will settle, so it can never finish";

static IMAGE: OnceCell<Image> = OnceCell::new();

/// The TypeScript declarations a workflow is checked against: its host API, with the option
/// spellings the engine accepts.
pub static DECLARATIONS: LazyLock<String> = LazyLock::new(|| {
    let union = |names: &mut dyn Iterator<Item = &str>| {
        names
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(UNION_SEPARATOR)
    };
    DECLARATIONS_TEMPLATE
        .replace(
            CAPABILITY_MODES_SLOT,
            &union(&mut CAPABILITY_MODE_NAMES.iter().map(|(name, _)| *name)),
        )
        .replace(
            MODEL_JOBS_SLOT,
            &union(&mut MODEL_JOB_NAMES.iter().map(|(name, _)| *name)),
        )
});

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    #[error("meta: {0}")]
    Meta(#[from] MetaError),
    #[error("the script does not type-check:\n{0}")]
    Check(String),
    #[error("the JavaScript runtime is unavailable: {0}")]
    Unavailable(String),
}

/// Starts compiling the runtime, the workflow image and the type checker in the background.
pub fn warm() {
    workcell_js_runtime::warm();
    Checker::warm();
    if IMAGE.get().is_none() {
        smol::spawn(async {
            image(&IMAGE, &|_| {}, &EngineLimits::default())
                .await
                .map(drop)
        })
        .detach();
    }
}

/// One attempt's inputs besides the program.
pub struct RunParams<S> {
    pub args: Value,
    /// The run's journal: empty for a first attempt, as stored for a resume.
    pub journal: Journal,
    /// Where the journal is kept. A failed call's settlement reaches it only with the next write,
    /// so an attempt that ends on an uncaught failure leaves that call to run again on resume.
    pub sink: S,
    pub host: Arc<dyn WorkflowHost>,
    pub agent_budget: u32,
}

/// A workflow script ready to run: its header and its body as JavaScript.
pub struct Program {
    meta: WorkflowMeta,
    javascript: String,
    /// Where the JavaScript came from in the script, whose lines and columns the body keeps.
    source_map: SourceMap,
    image: &'static Image,
    limits: EngineLimits,
}

impl Program {
    /// Reads the header and type checks the script against [`DECLARATIONS`]. Any type error
    /// refuses it, each at its line and column.
    pub async fn check(source: &str, progress: &Arc<dyn PhaseSink>) -> Result<Self, EngineError> {
        Self::prepare(source, progress, true).await
    }

    /// Reads the header and removes the types without checking them: a resume runs what was
    /// checked when the run started.
    pub async fn strip(source: &str, progress: &Arc<dyn PhaseSink>) -> Result<Self, EngineError> {
        Self::prepare(source, progress, false).await
    }

    async fn prepare(
        source: &str,
        progress: &Arc<dyn PhaseSink>,
        check: bool,
    ) -> Result<Self, EngineError> {
        let (meta, body) = parse_script(source)?;
        let limits = EngineLimits::default();
        let image = image(&IMAGE, &**progress, &limits).await?;
        let (javascript, source_map) = strip(body, progress, check).await?;
        Ok(Self {
            meta,
            javascript,
            source_map,
            image,
            limits,
        })
    }

    /// The same script on another image of the prelude, prepared for `limits`.
    pub(crate) async fn rebased(
        self,
        cell: &'static OnceCell<Image>,
        limits: EngineLimits,
    ) -> Result<Self, EngineError> {
        Ok(Self {
            image: image(cell, &|_| {}, &limits).await?,
            limits,
            ..self
        })
    }

    pub fn meta(&self) -> &WorkflowMeta {
        &self.meta
    }

    /// What a first attempt's journal starts from.
    pub fn start_record(&self, seed: u64, start_unix_ms: u64) -> StartRecord {
        StartRecord {
            surface: Surface::Workflow,
            seed,
            start_unix_ms,
            deadline_unix_ms: None,
            fingerprint: self.image.fingerprint().digest(),
            source: source_digest(&self.javascript),
            store: None,
        }
    }

    /// Runs one attempt to its outcome on the calling thread, which it blocks.
    pub fn run<S: JournalSink + 'static>(&self, params: RunParams<S>) -> WorkflowOutcome {
        let RunParams {
            args,
            journal,
            sink,
            host,
            agent_budget,
        } = params;
        let args = args.to_string();
        if args.len() > self.limits.max_args_bytes {
            return WorkflowOutcome::Failed(format!(
                "args are {} bytes; the limit is {}",
                args.len(),
                self.limits.max_args_bytes
            ));
        }
        let shared = Shared::new(journal.settled() > 0);
        let mut session = Session {
            args,
            agent_budget,
            limits: self.limits.clone(),
            host: Arc::clone(&host),
            shared: Arc::clone(&shared),
        };
        let sink = HeldFailures {
            sink,
            held: Vec::new(),
            shared: Arc::clone(&shared),
        };
        let opened = DurableRun::open(
            self.image,
            &self.javascript,
            journal,
            move |name: &str, args: &str| session.call(name, args),
            sink,
            |_: &HostCall| true,
            now_unix_micros(),
        );
        lock(&shared).replaying = false;
        let (mut durable, mut step) = match opened {
            Ok(opened) => opened,
            Err(error) => return failed(&error),
        };
        host.watch(durable.stop_handle());
        let mut outstanding = 0_usize;
        let mut refused = VecDeque::new();
        let state = loop {
            if !step.dispatch.is_empty() {
                let mut started = Vec::with_capacity(step.dispatch.len());
                for call in &step.dispatch {
                    match host_request(call) {
                        Ok(request) => started.push((key_of(call.id), request)),
                        Err(error) => refused.push_back((call.id, error)),
                    }
                }
                outstanding += started.len();
                if !started.is_empty() {
                    host.start(started);
                }
            }
            if step.state != State::Pending {
                break step.state;
            }
            let (call, reply) = match refused.pop_front() {
                Some((call, error)) => (call, Err(error)),
                None if outstanding == 0 => break State::Pending,
                None => {
                    outstanding -= 1;
                    let Some((key, reply)) = host.next() else {
                        return WorkflowOutcome::Cancelled;
                    };
                    let Some(call) = call_of(key) else {
                        return WorkflowOutcome::Failed(format!(
                            "the host answered {key}, which no call has"
                        ));
                    };
                    match settlement(reply) {
                        Ok(settled) => (call, settled),
                        Err(outcome) => return outcome,
                    }
                }
            };
            step = match durable.settle(
                call,
                reply.as_deref().map_err(String::as_str),
                now_unix_micros(),
            ) {
                Ok(step) => step,
                Err(error) => return failed(&error),
            };
        };
        self.outcome(state, &shared)
    }

    fn outcome(&self, state: State, shared: &SharedState) -> WorkflowOutcome {
        match state {
            State::Fulfilled(json) => {
                let json = json.unwrap_or_else(|| Value::Null.to_string());
                if json.len() > self.limits.max_output_bytes {
                    return WorkflowOutcome::Failed(format!(
                        "the result is {} bytes; the limit is {}",
                        json.len(),
                        self.limits.max_output_bytes
                    ));
                }
                WorkflowOutcome::Completed(serde_json::from_str(&json).unwrap_or(Value::Null))
            }
            State::Rejected(thrown) => WorkflowOutcome::Failed(self.rejected(&thrown)),
            State::Pending => WorkflowOutcome::Failed(NEVER_SETTLES.to_owned()),
            State::Terminated(Termination::Cancelled) => WorkflowOutcome::Cancelled,
            State::Terminated(Termination::Host(reason)) => match lock(shared).halt.take() {
                Some(Halt::Pause { kind, message }) => WorkflowOutcome::Paused { kind, message },
                Some(Halt::Fatal(reason)) => WorkflowOutcome::Failed(reason),
                None => WorkflowOutcome::Failed(reason),
            },
            State::Terminated(termination) => WorkflowOutcome::Failed(self.limit(termination)),
        }
    }

    /// A rejection as the run's failure: the error, placed at the innermost frame of its stack
    /// in the script, or for a failed host call, at the call.
    fn rejected(&self, thrown: &str) -> String {
        let headline = thrown.lines().next().unwrap_or_default();
        match self.source_map.locate(thrown) {
            Some(Location { line, column }) => format!("{headline} (line {line}, column {column})"),
            None => headline.to_owned(),
        }
    }

    fn limit(&self, termination: Termination) -> String {
        match termination {
            Termination::PollBudget => "the workflow used up its compute budget".to_owned(),
            Termination::WallTime => format!(
                "the workflow computed for longer than {:?}",
                self.limits.guest_time
            ),
            Termination::MemoryCap => format!(
                "the workflow needed more than {} MiB of memory",
                self.limits.memory_bytes / BYTES_PER_MIB
            ),
            Termination::HostCallCap => format!(
                "the workflow exceeded its limit of {} host calls",
                self.limits.max_host_calls
            ),
            Termination::StackOverflow => "the workflow recursed too deeply".to_owned(),
            Termination::Host(reason) => reason,
            Termination::Cancelled => String::new(),
        }
    }
}

/// The process's image of the prelude in `cell`, prepared for `limits` on first use.
async fn image(
    cell: &'static OnceCell<Image>,
    progress: &dyn PhaseSink,
    limits: &EngineLimits,
) -> Result<&'static Image, EngineError> {
    let unavailable =
        |error: workcell_js_runtime::Error| EngineError::Unavailable(error.to_string());
    let runtime_limits = limits.runtime();
    cell.get_or_try_init(|| async {
        let runtime = Runtime::shared_with(progress).await.map_err(unavailable)?;
        smol::unblock(move || Image::prepare(&runtime, PRELUDE, runtime_limits))
            .await
            .map_err(unavailable)
    })
    .await
}

/// `body` as JavaScript with where it came from, checked against [`DECLARATIONS`] first when
/// `check` is set.
async fn strip(
    body: String,
    progress: &Arc<dyn PhaseSink>,
    check: bool,
) -> Result<(String, SourceMap), EngineError> {
    let unavailable =
        |error: workcell_js_runtime::Error| EngineError::Unavailable(error.to_string());
    let checker = Checker::shared(&**progress).await.map_err(unavailable)?;
    let progress = Arc::clone(progress);
    let checked = smol::unblock(move || match check {
        true => checker.check_and_strip(&DECLARATIONS, &body, &progress),
        false => checker.strip(&body, &progress),
    })
    .await
    .map_err(unavailable)?;
    let errors: Vec<String> = checked
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.category == Category::Error)
        .map(ToString::to_string)
        .collect();
    match checked.javascript {
        Some(javascript) if errors.is_empty() => Ok((javascript, checked.source_map)),
        _ => Err(EngineError::Check(errors.join("\n"))),
    }
}

/// Holds failed settlements back until the journal's next write, and keeps the replay flag the
/// prelude's emissions read.
struct HeldFailures<S> {
    sink: S,
    held: Vec<(CallId, Settlement)>,
    shared: SharedState,
}

impl<S: JournalSink> HeldFailures<S> {
    fn flush(&mut self) -> Result<(), S::Error> {
        for (call, settlement) in std::mem::take(&mut self.held) {
            self.sink.settled(call, &settlement)?;
        }
        Ok(())
    }
}

impl<S: JournalSink> JournalSink for HeldFailures<S> {
    type Error = S::Error;

    fn issued(&mut self, calls: &[(CallId, Entry)]) -> Result<(), S::Error> {
        self.flush()?;
        self.sink.issued(calls)
    }

    fn settled(&mut self, call: CallId, settlement: &Settlement) -> Result<(), S::Error> {
        if !settlement.ok {
            self.held.push((call, settlement.clone()));
            return Ok(());
        }
        self.flush()?;
        self.sink.settled(call, settlement)
    }

    fn finish(&mut self, ending: &Ending) -> Result<(), S::Error> {
        if matches!(ending, Ending::Fulfilled(_)) {
            self.flush()?;
        }
        self.sink.finish(ending)
    }

    fn replaying(&mut self, delivered: usize, total: usize) {
        lock(&self.shared).replaying = delivered + 1 < total;
        self.sink.replaying(delivered, total);
    }
}

/// How a host reply settles the script's promise, or the outcome it ends the attempt with.
fn settlement(reply: HostReply) -> Result<Result<String, String>, WorkflowOutcome> {
    match reply {
        Ok(value) => Ok(Ok(workcell_js_runtime::safe_integers(value).to_string())),
        Err(error @ (HostError::Failed(_) | HostError::Scratch(_))) => Ok(Err(error.to_string())),
        Err(HostError::Cancelled) => Err(WorkflowOutcome::Cancelled),
        Err(HostError::BudgetExhausted) => Err(WorkflowOutcome::BudgetLimited),
    }
}

fn failed(error: &DurableError) -> WorkflowOutcome {
    WorkflowOutcome::Failed(error.to_string())
}

fn key_of(call: CallId) -> CallKey {
    CallKey(u64::from(call.0) + CallKey::FIRST.0)
}

fn call_of(key: CallKey) -> Option<CallId> {
    key.0
        .checked_sub(CallKey::FIRST.0)
        .and_then(|id| u32::try_from(id).ok())
        .map(CallId)
}

pub(crate) fn now_unix_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_micros()).unwrap_or(u64::MAX)
        })
}

#[cfg(test)]
mod tests;
