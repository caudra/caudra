//! Runs `code` snippets as TypeScript on Workcell's JavaScript runtime, durably.
//!
//! A snippet is an async function body, checked against the declarations of everything its
//! gateway exposes, stripped to JavaScript, then run in a fresh guest restored from one image of
//! [`PRELUDE`]. The prelude is the same for every run: each namespace is a proxy whose members are
//! async host calls, resolved by name when first read. Every such call, `help()` among them, is
//! journaled before the gateway makes it, so a run a crash stopped resumes (see
//! [`JsRunner::resume`]) without repeating a call that was not safe to repeat. `console`,
//! `store` and `load` are answered synchronously, identically on every attempt, and need no
//! journal.

mod capture;
mod host;
mod python;
mod store;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::mem;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_lock::OnceCell;
use caudra_storage::id::ScriptRunId;
use caudra_storage::script_runs::ScriptSurface;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use serde::Deserialize;
use serde_json::Value;
use smol::Task;
use workcell_js_runtime::{
    CallClass, CallId, CallPolicy, Category, Checker, Diagnostic, DurableError, DurableRun,
    HostCall, Image, Journal, Limits, Phase, PhaseSink, Refusal, Runtime, StartRecord, State,
    Surface, Termination, Unhandled, source_digest,
};

pub(crate) use self::capture::STREAM_CAPTURE_BYTES;
pub(crate) use self::host::GONE;
use self::host::{gone, is_help, rejection, script_call, settlement, sync_host, unstarted};
use self::store::{CodeSink, Inputs, RunJournal, Shared, SharedState, Shown, Store, lock, shown};
use super::output::{Unobserved, UnobservedRejection};
use super::runner::{
    ErrorCode, ReplNote, ReplState, RunFuture, RunRecord, ScriptCall, ScriptError, ScriptErrorKind,
    ScriptException, ScriptHost, ScriptInvocation, ScriptOutcome, ScriptOutput, ScriptReply,
    ScriptResume, ScriptRun, ScriptRunner, ScriptStatus, Started,
};
use crate::cancel::CancelToken;
use crate::script_journal::{ScriptJournalError, StoredJournal};

const PRELUDE: &str = include_str!("prelude.js");
/// Host calls in flight at once; later ones wait their turn.
const MAX_CONCURRENT_CALLS: usize = 8;
/// Host calls one run may make, its resumes included: the journal records the budget and which
/// calls count. One past it rejects where it was made; `help()` is free. The runtime's own,
/// larger cap ends a run that keeps calling anyway.
const MAX_HOST_CALLS: u32 = 100;
/// QuickJS interrupt polls one run may spend, about 10^9 bytecode operations.
const POLL_BUDGET: u64 = 100_000;
/// A loop that never ends, for tests whose run only its deadline may stop. A bare
/// `while (true) {}` spends [`POLL_BUDGET`] in about three seconds on a fast machine, so the
/// budget could stop it first. Each turn of this one scans a long string in one operation, so
/// it would take hours to spend the budget.
#[cfg(test)]
pub(crate) const SPIN_UNTIL_STOPPED: &str =
    "const haystack = \"x\".repeat(65536);\nwhile (haystack.indexOf(\"y\") < 0) {}";
const BYTES_PER_MIB: usize = 1024 * 1024;
/// Linear memory one run may grow to.
const MEMORY_BYTES: usize = 256 * BYTES_PER_MIB;
/// Time inside the guest across one run. A run's deadline bounds its real time; this stays fixed
/// because the limits are part of the image a resume must match.
const GUEST_WALL_TIME: Duration = Duration::from_secs(600);
const MICROS_PER_MILLI: u64 = 1_000;
const RUNNING: &str = "running";
const TYPE_ERROR: &str = "TypeError";
const ERROR: &str = "Error";
const CALL_LIMIT: &str = "This run made as many host calls as one run may. Batch the work into fewer calls. Pass a whole list where a call takes one, such as every id to one `graph.get(g, ids)` and every op to one `graph.patch(g, ops)`. Continue in another run, keeping what you need with `store()`.";
const NEVER_SETTLES: &str =
    "the snippet awaits a promise nothing will settle, so it can never finish";
const INTERRUPTED: &str =
    "Caudra stopped while this call ran. Its effects are unknown, so it was not made again";
const INPUTS_UNREADABLE: &str =
    "the values and namespaces this run started with are missing or unreadable";
const HANDLE_UNREADABLE: &str =
    "the journaled handle of this call's started work is not valid JSON, so it cannot be waited on";

static IMAGE: OnceCell<Image> = OnceCell::new();

/// Runs snippets on the process's JavaScript runtime and its shared type checker.
#[derive(Default)]
pub struct JsRunner {
    /// `None` uses the process's shared checker.
    checker: Option<&'static Checker>,
}

impl JsRunner {
    /// Starts compiling the runtime and the type checker in the background.
    pub fn warm() {
        workcell_js_runtime::warm();
        Checker::warm();
    }

    #[cfg(test)]
    fn with_checker(checker: &'static Checker) -> Self {
        Self {
            checker: Some(checker),
        }
    }

    /// Resumes a stored code run, which a crash left running, from its journal. Calls the run
    /// already settled are fed back, not made again; a durable call whose start had returned is
    /// waited on again; any other in flight at the crash is made again only when its module says
    /// that is safe, and otherwise rejects where it was awaited. The run counts as external from
    /// its start, since the calls fed back do not say whether outside text came with them.
    async fn pick_up(&self, resume: ScriptResume) -> ScriptOutcome {
        let ScriptResume {
            state_dir,
            run_id,
            code,
            host,
            cancel,
        } = resume;
        let started = Instant::now();
        let status = Status::new(host.clone());
        let javascript = match self.strip(code, &status).await {
            Ok(javascript) => javascript,
            Err(output) => return outcome(Some(*output)),
        };
        let image = match image(&*status).await {
            Ok(image) => image,
            Err(message) => return unavailable(message),
        };
        let resumed = {
            let run_id = run_id.clone();
            smol::unblock(move || {
                let (sink, journal) =
                    StoredJournal::resume(SessionDatabase::open(&state_dir)?, run_id)?;
                let recorded = sink.read()?;
                Ok::<_, ScriptJournalError>((sink, journal, recorded))
            })
            .await
        };
        let (journal_sink, journal, recorded) = match resumed {
            Ok(resumed) => resumed,
            Err(error) => return unavailable(error.to_string()),
        };
        let Some(Ok(Inputs {
            store,
            namespaces,
            bindings,
            read,
        })) = journal.start().inputs.as_deref().map(Inputs::parse)
        else {
            return unavailable(INPUTS_UNREADABLE.to_owned());
        };
        let gone = gone_since(&namespaces, &bindings, &host.namespaces(), &host.bindings());
        let run = Prepared {
            image,
            javascript,
            run_id,
            journal,
            journal_sink: Some(Box::new(journal_sink)),
            shared: Shared::new(store, true),
            started_with: StartedWith {
                namespaces,
                bindings,
                gone,
            },
            read: read.into_iter().chain(recorded).collect(),
            host,
            status,
            cancel,
            started,
        };
        ScriptOutcome {
            external: true,
            ..outcome(run.drive().await)
        }
    }

    async fn checker(&self, status: &Arc<Status>) -> Result<&'static Checker, String> {
        match self.checker {
            Some(checker) => Ok(checker),
            None => Checker::shared(&**status)
                .await
                .map_err(|error| error.to_string()),
        }
    }

    /// The snippet as JavaScript, checked against `host`'s declarations, or why it cannot run.
    async fn check(&self, code: String, status: &Arc<Status>) -> Result<String, Box<ScriptOutput>> {
        let checker = self.checker(status).await.map_err(refusal)?;
        let declarations = status.host.declarations();
        let progress: Arc<dyn PhaseSink> = status.clone();
        let (code, checked) = smol::unblock(move || {
            let checked = checker.check_and_strip(&declarations, &code, &progress);
            (code, checked)
        })
        .await;
        let checked = checked.map_err(|error| refusal(error.to_string()))?;
        if python::refused(&code, &checked.diagnostics) {
            return Err(Box::new(ScriptOutput::refused(
                ScriptStatus::Rejected,
                python::GUIDANCE,
            )));
        }
        javascript(checked.diagnostics, checked.javascript)
    }

    /// The snippet as JavaScript with its types removed, unchecked: a resume runs what was
    /// checked when it started.
    async fn strip(&self, code: String, status: &Arc<Status>) -> Result<String, Box<ScriptOutput>> {
        let checker = self.checker(status).await.map_err(refusal)?;
        let progress: Arc<dyn PhaseSink> = status.clone();
        let checked = smol::unblock(move || checker.strip(&code, &progress))
            .await
            .map_err(|error| refusal(error.to_string()))?;
        javascript(checked.diagnostics, checked.javascript)
    }

    async fn execute(&self, run: ScriptRun) -> ScriptOutcome {
        let started = Instant::now();
        let ScriptRun {
            code,
            host,
            mut state,
            cancel,
            reset,
            timeout,
            record,
        } = run;
        let kept = state.take().and_then(ReplState::into_inner::<String>);
        let status = Status::new(host.clone());
        let (start, note) = match (reset, &record) {
            (true, _) => (Store::default(), None),
            (false, Some(record)) => match stored_start(record).await {
                Ok(start) => (start, None),
                Err(error) => {
                    tracing::warn!(%error, session = %record.session_id, "could not read the stored code values");
                    (Store::default(), Some(ReplNote::RestoreFailed))
                }
            },
            (false, None) => match kept.as_deref().map(Store::parse).transpose() {
                Ok(start) => (start.unwrap_or_default(), None),
                Err(_) => (Store::default(), Some(ReplNote::RestoreFailed)),
            },
        };
        let start_json = start.to_json();
        state.keep(Some(ReplState::new(start_json.len(), start_json)));
        let image = match image(&*status).await {
            Ok(image) => image,
            Err(message) => return unavailable(message),
        };
        let javascript = match self.check(code, &status).await {
            Ok(javascript) => javascript,
            Err(output) => return outcome(Some(*output)),
        };
        let inputs = Inputs {
            store: start,
            namespaces: host.namespaces(),
            bindings: host.bindings(),
            read: host.read(),
        };
        let now_ms = now_unix_micros() / MICROS_PER_MILLI;
        let start_record = StartRecord {
            surface: Surface::Code,
            seed: fastrand::u64(..),
            start_unix_ms: now_ms,
            deadline_unix_ms: timeout.map(|timeout| {
                now_ms.saturating_add(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX))
            }),
            fingerprint: image.fingerprint().digest(),
            source: source_digest(&javascript),
            inputs: Some(inputs.to_json()),
            call_budget: Some(MAX_HOST_CALLS),
        };
        let run_id = ScriptRunId::generate().to_string();
        let (journal_sink, journal) = match record {
            Some(record) => match begin(record, run_id.clone(), start_record).await {
                Ok((sink, journal)) => (Some(Box::new(sink) as Box<dyn RunJournal>), journal),
                Err(error) => return unavailable(error.to_string()),
            },
            None => (None, Journal::new(start_record)),
        };
        let Inputs {
            store,
            namespaces,
            bindings,
            ..
        } = inputs;
        let shared = Shared::new(store, false);
        let run = Prepared {
            image,
            javascript,
            run_id,
            journal,
            journal_sink,
            shared: shared.clone(),
            started_with: StartedWith {
                namespaces,
                bindings,
                gone: Vec::new(),
            },
            read: Vec::new(),
            host,
            status,
            cancel,
            started,
        };
        let output = run.drive().await;
        let returned = output
            .as_ref()
            .is_some_and(|output| output.status == ScriptStatus::Completed);
        let (end, external) = {
            let shared = lock(&shared);
            (shared.end(returned).to_json(), shared.external)
        };
        state.keep(Some(ReplState::new(end.len(), end)));
        ScriptOutcome {
            note,
            external,
            ..outcome(output)
        }
    }
}

impl ScriptRunner for JsRunner {
    fn run(&self, run: ScriptRun) -> RunFuture {
        let runner = Self {
            checker: self.checker,
        };
        Box::pin(async move { runner.execute(run).await })
    }

    fn resume(&self, resume: ScriptResume) -> RunFuture {
        let runner = Self {
            checker: self.checker,
        };
        Box::pin(async move { runner.pick_up(resume).await })
    }
}

/// What the run's card says it is doing, told to the host only when it changes.
struct Status {
    host: Arc<dyn ScriptHost>,
    last: Mutex<String>,
}

impl Status {
    fn new(host: Arc<dyn ScriptHost>) -> Arc<Self> {
        Arc::new(Self {
            host,
            last: Mutex::default(),
        })
    }

    fn set(&self, status: &str) {
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != status {
            status.clone_into(&mut last);
            self.host.status(status);
        }
    }
}

impl PhaseSink for Status {
    fn publish(&self, phase: Phase) {
        self.set(phase.label());
    }
}

/// The namespaces a run started with, which its calls are checked against on every attempt.
struct StartedWith {
    /// Those its globals resolve to.
    namespaces: Vec<String>,
    /// What each of `namespaces` that could name something else later was bound to, and what
    /// a call reaches by name outside them, keyed apart from every namespace.
    bindings: BTreeMap<String, Value>,
    /// Those of `namespaces` the host no longer defines or binds otherwise, which a resumed run's
    /// calls find gone.
    gone: Vec<String>,
}

/// A run ready to start or resume.
struct Prepared {
    image: &'static Image,
    javascript: String,
    /// Names the run in its calls' keys: its journal's id, or one of its own when it keeps none.
    run_id: String,
    journal: Journal,
    journal_sink: Option<Box<dyn RunJournal>>,
    shared: SharedState,
    started_with: StartedWith,
    /// The references a resume marks read again once its journal is accepted: those its run
    /// started with and those its settled calls showed. None for a fresh run.
    read: Vec<String>,
    host: Arc<dyn ScriptHost>,
    status: Arc<Status>,
    cancel: CancelToken,
    started: Instant,
}

impl Prepared {
    /// Runs until the script settles and every call it made, awaited or not, has settled too.
    /// `None` when it was cancelled before the script settled. The guest is stopped on a cancel
    /// from its start on, replay included.
    async fn drive(self) -> Option<ScriptOutput> {
        let Self {
            image,
            javascript,
            run_id,
            journal,
            journal_sink,
            shared,
            started_with,
            read,
            host,
            status,
            cancel,
            started,
        } = self;
        status.set(RUNNING);
        let shown = Shown::default();
        let sink = CodeSink {
            journal: journal_sink,
            shared: shared.clone(),
            status: status.clone(),
            shown: shown.clone(),
        };
        let sync = sync_host(started_with.namespaces.clone(), shared.clone());
        let policy = Policy {
            host: host.clone(),
            run_id: run_id.clone(),
        };
        let deadline_unix_ms = journal.start().deadline_unix_ms;
        let created =
            smol::unblock(move || DurableRun::new(image, journal, sync, sink, policy)).await;
        let durable = match created {
            Ok(durable) => durable.draining(),
            Err(error) => return Some(failed(&error, &shared, started)),
        };
        let (mut durable, opened) = durable
            .off_thread(cancel.cancelled(), move |durable| {
                durable.start(&javascript, now_unix_micros())
            })
            .await;
        let mut step = match opened {
            Ok(step) => step,
            Err(error) => return Some(failed(&error, &shared, started)),
        };
        host.resuming(read);
        let mut calls = Calls::new(
            host,
            run_id,
            started_with,
            deadline_unix_ms,
            shown,
            shared.clone(),
        );
        let mut unhandled = None;
        let state = loop {
            unhandled = unhandled.or(step.unhandled.take());
            calls.dispatch(mem::take(&mut step.dispatch));
            calls.reattach(mem::take(&mut step.reattach));
            let waiting = calls.waiting();
            if matches!(step.state, State::Terminated(_))
                || (step.state != State::Pending && waiting == 0)
            {
                break step.state.clone();
            }
            if cancel.is_cancelled() {
                break stopped(&step.state);
            }
            if waiting == 0 {
                break State::Pending;
            }
            status.set(&format!(
                "waiting on {waiting} call{}",
                if waiting == 1 { "" } else { "s" }
            ));
            let (call, reply) = match cancel.race(calls.next()).await {
                Ok(Arrival::Settled(call, reply)) => (call, reply),
                Ok(Arrival::Started(call, handle)) => {
                    let (back, written) = durable
                        .off_thread(cancel.cancelled(), move |durable| {
                            durable.started(call, handle)
                        })
                        .await;
                    durable = back;
                    match written {
                        Ok(()) => continue,
                        Err(_) if step.state != State::Pending => break step.state.clone(),
                        Err(error) => return Some(failed(&error, &shared, started)),
                    }
                }
                Err(_) => break stopped(&step.state),
            };
            status.set(RUNNING);
            let (back, settled) = durable
                .off_thread(cancel.cancelled(), move |durable| {
                    durable.settle(
                        call,
                        reply.as_deref().map_err(String::as_str),
                        now_unix_micros(),
                    )
                })
                .await;
            durable = back;
            step = match settled {
                Ok(step) => step,
                Err(_) if step.state != State::Pending => break step.state.clone(),
                Err(error) => return Some(failed(&error, &shared, started)),
            };
        };
        if step.state == State::Pending || calls.waiting() > 0 {
            let cancelled = smol::unblock(move || durable.cancel()).await;
            if let Err(error) = cancelled {
                tracing::warn!(%error, "could not record the end of a stopped code run");
            }
        }
        status.set("");
        rendered(state, unhandled, &shared, started)
    }
}

/// What a resumed run started with and finds changed: a namespace no longer defined or bound
/// otherwise, and a binding of its own, such as an app reached only by name, bound otherwise.
fn gone_since(
    namespaces: &[String],
    bindings: &BTreeMap<String, Value>,
    defined: &[String],
    bound: &BTreeMap<String, Value>,
) -> Vec<String> {
    let changed = |key: &String| bindings.get(key) != bound.get(key);
    namespaces
        .iter()
        .filter(|namespace| !defined.contains(namespace) || changed(namespace))
        .chain(
            bindings
                .keys()
                .filter(|key| !namespaces.contains(key) && changed(key)),
        )
        .cloned()
        .collect()
}

/// What reaches a run's driver from its calls, in the order it happened: a durable call's handle
/// always before that call's reply.
enum Arrival {
    Started(CallId, String),
    Settled(CallId, Result<String, String>),
}

/// The host calls a run has made and not yet settled: at most [`MAX_CONCURRENT_CALLS`] running,
/// the rest queued, and what they report in the order it arrives. A durable call holds its slot
/// through its start and its wait. A call on, or reaching through an argument, a namespace the
/// run did not start with or that is in `gone` is refused without reaching the host, and a
/// call's timeout ends by the run's deadline.
struct Calls {
    host: Arc<dyn ScriptHost>,
    run_id: String,
    started_with: StartedWith,
    deadline_unix_ms: Option<u64>,
    shown: Shown,
    shared: SharedState,
    /// Each call with the handle to wait on when a resume reattaches it.
    queued: VecDeque<(CallId, ScriptCall, Option<Value>)>,
    running: HashMap<CallId, Task<()>>,
    unsettled: usize,
    arrivals: flume::Sender<Arrival>,
    arrived: flume::Receiver<Arrival>,
}

impl Calls {
    fn new(
        host: Arc<dyn ScriptHost>,
        run_id: String,
        started_with: StartedWith,
        deadline_unix_ms: Option<u64>,
        shown: Shown,
        shared: SharedState,
    ) -> Self {
        let (arrivals, arrived) = flume::unbounded();
        Self {
            host,
            run_id,
            started_with,
            deadline_unix_ms,
            shown,
            shared,
            queued: VecDeque::new(),
            running: HashMap::new(),
            unsettled: 0,
            arrivals,
            arrived,
        }
    }

    fn dispatch(&mut self, calls: Vec<HostCall>) {
        for call in calls {
            self.admit(&call, None);
        }
        self.start_queued();
    }

    /// Waits again on durable calls a resume found started, each on its journaled handle.
    fn reattach(&mut self, calls: Vec<(HostCall, String)>) {
        for (call, handle) in calls {
            match serde_json::from_str(&handle) {
                Ok(handle) => self.admit(&call, Some(handle)),
                Err(_) => {
                    self.unsettled += 1;
                    let error = ScriptError::new(ScriptErrorKind::Runtime, HANDLE_UNREADABLE)
                        .with_code(ErrorCode::Unavailable);
                    self.reply(call.id, Err(error));
                }
            }
        }
        self.start_queued();
    }

    fn admit(&mut self, call: &HostCall, handle: Option<Value>) {
        self.unsettled += 1;
        let script = match script_call(&*self.host, &self.run_id, call) {
            Ok(script) => script,
            Err(error) => return self.reply(call.id, Err(error)),
        };
        if self.host.external(&script) {
            lock(&self.shared).external = true;
        }
        let StartedWith {
            namespaces,
            bindings,
            gone: gone_since,
        } = &self.started_with;
        let checked = script
            .namespace
            .clone()
            .into_iter()
            .chain(self.host.reached(&script, bindings));
        for namespace in checked {
            if gone_since.contains(&namespace) {
                return self.reply(call.id, Err(gone(&namespace)));
            }
            if !namespaces.contains(&namespace) && !bindings.contains_key(&namespace) {
                return self.reply(call.id, Err(unstarted(&namespace)));
            }
        }
        self.queued.push_back((call.id, script, handle));
    }

    fn start_queued(&mut self) {
        while self.running.len() < MAX_CONCURRENT_CALLS
            && let Some((id, call, handle)) = self.queued.pop_front()
        {
            let timeout = call.timeout.map(|timeout| self.until_deadline(timeout));
            let call = ScriptCall { timeout, ..call };
            let before = self.host.read();
            let invocation = match handle {
                None => self.host.call(call),
                Some(handle) => self.host.reattach(call, handle),
            };
            let showed: Vec<String> = self
                .host
                .read()
                .into_iter()
                .filter(|reference| !before.contains(reference))
                .collect();
            if !showed.is_empty() {
                shown(&self.shown).insert(id, showed);
            }
            let reply = match invocation {
                ScriptInvocation::Ready(reply) => {
                    self.reply(id, reply);
                    continue;
                }
                ScriptInvocation::Deferred(reply) => reply,
                ScriptInvocation::Durable(start) => {
                    let arrivals = self.arrivals.clone();
                    start(Started::new(move |handle| {
                        let _ = arrivals.send(Arrival::Started(id, handle.to_string()));
                    }))
                }
            };
            let arrivals = self.arrivals.clone();
            let task = smol::spawn(async move {
                let _ = arrivals.send(Arrival::Settled(id, settlement(reply.await)));
            });
            self.running.insert(id, task);
        }
    }

    fn reply(&self, id: CallId, reply: ScriptReply) {
        let _ = self.arrivals.send(Arrival::Settled(id, settlement(reply)));
    }

    /// `timeout`, cut to the time left before the run's deadline.
    fn until_deadline(&self, timeout: Duration) -> Duration {
        let Some(deadline) = self.deadline_unix_ms else {
            return timeout;
        };
        let left = deadline.saturating_sub(now_unix_micros() / MICROS_PER_MILLI);
        timeout.min(Duration::from_millis(left))
    }

    fn waiting(&self) -> usize {
        self.unsettled
    }

    /// The next arrival. Only a settlement frees its call's slot.
    async fn next(&mut self) -> Arrival {
        let arrived = self.arrived.recv_async().await;
        let arrival = arrived.unwrap_or_else(|_| unreachable!("the calls hold a sender"));
        if let Arrival::Settled(id, _) = &arrival {
            self.unsettled -= 1;
            self.running.remove(id);
            self.start_queued();
        }
        arrival
    }
}

/// Which calls a resume may make again, as the host's modules say, which count against the
/// run's budget (all but `help()`), and how a call the run refuses rejects.
struct Policy {
    host: Arc<dyn ScriptHost>,
    run_id: String,
}

impl CallPolicy for Policy {
    fn classify(&self, call: &HostCall) -> CallClass {
        CallClass {
            replay_safe: script_call(&*self.host, &self.run_id, call)
                .is_ok_and(|call| self.host.replay_safe(&call)),
            charged: !is_help(call),
        }
    }

    fn refusal(&self, refusal: Refusal) -> String {
        match refusal {
            Refusal::Interrupted => rejection(
                &ScriptError::new(ScriptErrorKind::Runtime, INTERRUPTED)
                    .with_code(ErrorCode::Interrupted),
            ),
            Refusal::OverBudget { .. } => rejection(
                &ScriptError::new(ScriptErrorKind::Runtime, CALL_LIMIT)
                    .with_code(ErrorCode::CallLimit),
            ),
        }
    }
}

/// What a run stopped by the user or its deadline comes to: what the script returned or threw
/// when it had already settled, its calls left unfinished, and cancelled otherwise.
fn stopped(state: &State) -> State {
    match state {
        State::Pending => State::Terminated(Termination::Cancelled),
        settled => settled.clone(),
    }
}

/// The process's image of [`PRELUDE`], prepared on first use.
async fn image(progress: &dyn PhaseSink) -> Result<&'static Image, String> {
    IMAGE
        .get_or_try_init(|| async {
            let runtime = Runtime::shared_with(progress)
                .await
                .map_err(|error| error.to_string())?;
            smol::unblock(move || Image::prepare(&runtime, PRELUDE, limits()))
                .await
                .map_err(|error| error.to_string())
        })
        .await
}

fn limits() -> Limits {
    Limits {
        polls: POLL_BUDGET,
        wall_time: GUEST_WALL_TIME,
        memory_bytes: MEMORY_BYTES,
        ..Limits::default()
    }
}

/// The store a code run that `start` began started from, as JSON; `None` when its inputs cannot
/// be read.
pub fn started_store(start: &StartRecord) -> Option<String> {
    let inputs = Inputs::parse(start.inputs.as_deref()?).ok()?;
    Some(inputs.store.to_json())
}

/// The store the newest finished run of `record`'s conversation ended on.
async fn stored_start(record: &RunRecord) -> Result<Store, String> {
    let state_dir = record.state_dir.clone();
    let session = record.session_id;
    let conversation = record.conversation.clone();
    let stored = smol::unblock(move || -> Result<Option<String>, SessionError> {
        SessionDatabase::open(&state_dir)?.newest_script_store(
            session,
            ScriptSurface::Code,
            &conversation,
        )
    })
    .await
    .map_err(|error| error.to_string())?;
    stored
        .as_deref()
        .map(Store::parse)
        .transpose()
        .map(Option::unwrap_or_default)
        .map_err(|error| error.to_string())
}

async fn begin(
    record: RunRecord,
    run_id: String,
    start: StartRecord,
) -> Result<(StoredJournal, Journal), ScriptJournalError> {
    smol::unblock(move || {
        StoredJournal::begin(
            SessionDatabase::open(&record.state_dir)?,
            run_id,
            record.session_id,
            None,
            Some(record.tool_use_id),
            start,
        )
    })
    .await
}

/// The checked JavaScript, or the type errors that refuse it, each at its line and column.
fn javascript(
    diagnostics: Vec<Diagnostic>,
    javascript: Option<String>,
) -> Result<String, Box<ScriptOutput>> {
    let errors: Vec<String> = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.category == Category::Error)
        .map(ToString::to_string)
        .collect();
    match javascript {
        Some(javascript) if errors.is_empty() => Ok(javascript),
        _ => Err(Box::new(ScriptOutput {
            exception: Some(ScriptException {
                kind: TYPE_ERROR.to_owned(),
                message: errors.join("\n"),
                ..ScriptException::default()
            }),
            diagnostic: None,
            ..ScriptOutput::refused(ScriptStatus::Rejected, String::new())
        })),
    }
}

fn rendered(
    state: State,
    unhandled: Option<Unhandled>,
    shared: &SharedState,
    started: Instant,
) -> Option<ScriptOutput> {
    let mut output = streams(ScriptStatus::Completed, shared, started);
    if let Some(Unhandled { reasons, more }) = unhandled {
        output.unobserved = Unobserved {
            rejections: reasons.iter().map(|reason| unobserved(reason)).collect(),
            more,
        };
    }
    match state {
        State::Fulfilled(json) => {
            output.result = json
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or(Value::Null);
        }
        State::Rejected(thrown) => {
            output.status = ScriptStatus::Exception;
            output.exception = Some(exception(&thrown));
        }
        State::Terminated(Termination::Cancelled) => return None,
        State::Terminated(termination) => {
            output.status = ScriptStatus::Limited;
            output.diagnostic = Some(limit(termination));
        }
        State::Pending => {
            output.status = ScriptStatus::Exception;
            output.exception = Some(ScriptException {
                kind: ERROR.to_owned(),
                message: NEVER_SETTLES.to_owned(),
                ..ScriptException::default()
            });
        }
    }
    Some(output)
}

/// A run its driver ended: past its deadline, or with a journal or runtime it could not use.
fn failed(error: &DurableError, shared: &SharedState, started: Instant) -> ScriptOutput {
    let deadline = matches!(error, DurableError::DeadlineExpired { .. });
    ScriptOutput {
        diagnostic: Some(error.to_string()),
        timed_out: deadline,
        ..streams(
            match deadline {
                true => ScriptStatus::Limited,
                false => ScriptStatus::Unavailable,
            },
            shared,
            started,
        )
    }
}

fn streams(status: ScriptStatus, shared: &SharedState, started: Instant) -> ScriptOutput {
    let shared = lock(shared);
    ScriptOutput {
        status,
        result: Value::Null,
        stdout: shared.stdout.text.clone(),
        stderr: shared.stderr.text.clone(),
        stdout_truncated: shared.stdout.truncated,
        stderr_truncated: shared.stderr.truncated,
        exception: None,
        diagnostic: None,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        timed_out: false,
        unobserved: Unobserved::default(),
    }
}

/// What the prelude's `describe` hook says a snippet threw.
#[derive(Deserialize)]
struct Thrown {
    name: String,
    message: String,
    #[serde(default)]
    stack: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    suggestions: Vec<String>,
}

/// What the snippet threw, its stack after the message. Text that is not the prelude's
/// description, such as the guest's own when the hook failed, is the message of an `Error`.
fn exception(thrown: &str) -> ScriptException {
    let Ok(Thrown {
        name,
        message,
        stack,
        code,
        suggestions,
    }) = serde_json::from_str(thrown)
    else {
        return ScriptException {
            kind: ERROR.to_owned(),
            message: thrown.to_owned(),
            ..ScriptException::default()
        };
    };
    ScriptException {
        kind: name,
        message: match stack {
            Some(stack) => format!("{message}\n{stack}"),
            None => message,
        },
        code,
        suggestions,
    }
}

/// What a promise nothing awaited rejected with, read as [`exception`] reads what the snippet
/// threw.
fn unobserved(reason: &str) -> UnobservedRejection {
    match serde_json::from_str(reason) {
        Ok(Thrown {
            name,
            message,
            code,
            ..
        }) => UnobservedRejection {
            name,
            message,
            code,
        },
        Err(_) => UnobservedRejection {
            name: ERROR.to_owned(),
            message: reason.to_owned(),
            code: None,
        },
    }
}

fn limit(termination: Termination) -> String {
    match termination {
        Termination::PollBudget => {
            "The snippet used up its compute budget and was stopped. Do less work in one run."
                .to_owned()
        }
        Termination::WallTime => "The snippet computed for too long and was stopped.".to_owned(),
        Termination::MemoryCap => format!(
            "The snippet needed more than the {} MiB of memory a run may use and was stopped.",
            MEMORY_BYTES / BYTES_PER_MIB
        ),
        Termination::HostCallCap => {
            "The snippet kept making host calls past its limit and was stopped. Batch the work into fewer calls.".to_owned()
        }
        Termination::StackOverflow => "The snippet recursed too deeply and was stopped.".to_owned(),
        Termination::Host(reason) => reason,
        Termination::Cancelled => String::new(),
    }
}

fn outcome(output: Option<ScriptOutput>) -> ScriptOutcome {
    ScriptOutcome {
        output,
        ..ScriptOutcome::default()
    }
}

fn unavailable(message: String) -> ScriptOutcome {
    outcome(Some(refused_unavailable(message)))
}

fn refused_unavailable(message: String) -> ScriptOutput {
    ScriptOutput::refused(ScriptStatus::Unavailable, message)
}

fn refusal(message: String) -> Box<ScriptOutput> {
    Box::new(refused_unavailable(message))
}

fn now_unix_micros() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_micros()).unwrap_or(u64::MAX)
        })
}
