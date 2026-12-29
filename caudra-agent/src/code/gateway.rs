//! The gateway: everything a snippet run by the `code` tool can reach, and the only way a run
//! touches anything beyond its interpreter.
//!
//! Host modules describe the calls they offer. Every call they plan passes the checks a direct
//! tool call always did: plan and read-only modes, then the permission prompt, under an id of its
//! own (`<run>:<n>`) so the prompt and the run's card can find each other. A refusal throws
//! `PermissionError` where the call was made; only the user cancelling stops the run.

use std::collections::BTreeMap;
use std::mem;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use async_io::Timer;
use async_lock::Mutex as AsyncMutex;
use caudra_config::limits::{LimitPart, Refusal};
use caudra_config::{CODE_TOOL_NAME, ToolKey};
use caudra_storage::StateDir;
use caudra_storage::tool_ledger::ToolOutcome as LedgerOutcome;
use futures_lite::future;
use serde_json::{Map, Value};

use super::MODULE_DOCS;
use super::apps;
use super::args::{bind, text};
use super::board::BoardModule;
use super::decide::DecisionsModule;
use super::declarations::declarations;
use super::embed::EmbeddingsModule;
use super::history::HistoryModule;
use super::hosted::{HostedCall, HostedRun};
use super::messaging::MessagingModule;
use super::models::ModelsModule;
use super::module::{
    AbsentModule, CallFailure, DurablePlan, HostCallPlan, HostModule, MODULE_INTERFACE, MemberDoc,
    ModuleDoc, Prepared, ToolCallPlan,
};
use super::names::{APPS_MODULE, HELP, MCP_MODULE, MESSAGING_MODULE, renamed};
use super::output::{
    CALL_SOURCE, CodeCall, CodeCallStatus, CodeOutcome, CodeOutput, CodeProgressEvent,
    HostedResult, written_call,
};
use super::pstack::PstackModule;
use super::repeats::{Answer, printed_repeats, result_repeats};
use super::runner::{
    ErrorCode, ReplLease, ReplNote, RunFuture, RunRecord, ScriptCall, ScriptError, ScriptErrorKind,
    ScriptHost, ScriptInvocation, ScriptName, ScriptOutcome, ScriptOutput, ScriptReply,
    ScriptResume, ScriptRun, ScriptStatus, Started, installed,
};
use super::tool_module::{ToolModule, output_value};
use super::types::{Fallback, Param, Type};
use crate::agent::change_recording::{self, Recording};
use crate::agent::tool_dispatch::{self, CONTENT_CAUTION, Emit, Screened, error_type};
use crate::cancel::{CancelToken, CancelTrigger};
use crate::mcp::SEPARATOR;
use crate::mcp::code::module::{DOC as MCP_DOC, McpModule};
use crate::mcp::code::naming::closest;
use crate::mcp::output::{McpBlock, McpInteraction, McpOutput};
use crate::permissions::{
    PermissionExecutorKind, PermissionManager, PermissionSubject, guard_tool_call,
};
use crate::restart::RunDeadline;
use crate::spaces::space_block;
use crate::tools::native::batch::child_tool_use_id;
use crate::tools::registry::PermissionIntent;
use crate::tools::{READ_ONLY_TOOL_RESTRICTED, ToolContext, ToolEffect, ToolFailure};
use crate::types::ToolOutput;
use crate::{AgentEvent, ToolStartEvent};

/// A result larger than this throws rather than reaching the snippet.
pub const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;
/// What a call's card keeps of its result; the rest becomes an excerpt.
pub const MAX_CALL_DISPLAY_BYTES: usize = 64 * 1024;
/// The server column of a `decide()` or `rerank()` row.
pub const DECISIONS_ROW: &str = "decisions";

const EXCERPT_MARKER: &str = "\n[cut: the rest of this result was not kept]";
const CAUTION_FIELD: &str = "caution";
/// The field of a hosted value that names its tool's saved full output, filled in once dispatch
/// saved it.
pub(crate) const OUTPUT_ID_FIELD: &str = "output_id";
pub(super) const BLOCKED_IN_PLAN: &str = "plan mode allows only calls that change nothing, such as the MCP tools a recognised server marks read-only. To vouch for this server or tool, mark it `read_only` in your global permissions.toml and approve it in /permissions";
const UNFINISHED: &str = "did not finish: the run stopped first";
const UNKNOWN_NAME: &str = "Cannot find name '";
const NO_PROPERTY: &str = "Property '";
const NOT_ON_TYPE: &str = "' does not exist on type '";
/// What the checker says of a value put into an empty array literal, which it types `never[]`.
const NEVER_TYPE: &str = "type 'never";
pub(crate) const EMPTY_ARRAY_HINT: &str = "An empty array `[]` without a type is `never[]`, so nothing fits into it. Declare its type, as in `const ids: string[] = []`, or with a type a module declares, as in `const ops: graph.PatchOp[] = []`.";
pub(crate) const GUARD_NAME_SEPARATOR: &str = ":";
const NO_MCP: &str = "mcp is unavailable: no MCP server is enabled; add one in mcp.toml";
const HELP_PARAMS: &[&str] = &[HELP_TOPIC];
const HELP_TOPIC: &str = "topic";
const HELP_INDEX: &str = "Modules (`help(\"<module>\")` for one, `help(\"<module>.<name>\")` for a call, `help(\"<server>\")` for an MCP server):";
const AVAILABLE: &str = "available";
const BLOCKED_IN_SPACE: &str = "blocked in this space: ";
/// Says why a module is refused where only commands that read may run.
const STARTS_PROGRAMS: &str = "This module starts programs on this machine.";
/// Follows the call on the row of a durable call a resume waits on again.
pub(super) const RESUMED_SUFFIX: &str = ", resumed";
const NO_HANDLE: &str = "started work but its answer names nothing to wait on";
const NOT_DURABLE: &str =
    "this call started work Caudra could wait on before it stopped, and now starts none";
/// A durable call's start is never made again: one a crash stopped before its handle was journaled
/// rejects as interrupted on resume.
const DURABLE_REPLAY_SAFE: &str = "a durable call's start must not be replay-safe";
/// How long a call past its `withTimeout()` has to stop once cancelled, before it settles anyway.
const TIMEOUT_GRACE: Duration = Duration::from_secs(1);
/// How long a durable call waits before it reads again after its outcome read was lost, doubled
/// on each loss up to [`LOST_READ_BACKOFF_MOST`].
pub(super) const LOST_READ_BACKOFF_FIRST: Duration = Duration::from_millis(250);
const LOST_READ_BACKOFF_MOST: Duration = Duration::from_secs(30);
const NO_RUNNER: &str =
    "The `code` tool is unavailable: no code runner is installed in this process";
const GONE_NOTE: &str = "The values earlier `code` runs in this conversation kept with `store()` are gone (Caudra restarted, or the conversation was resumed, rewound or forked). This run started empty. Fetch what you need again.";
const RESTORE_FAILED_NOTE: &str =
    "The values earlier runs kept with `store()` could not be restored, so this run started empty.";
const RUN_DISCARDED_NOTE: &str =
    "The values this run stored could not be kept, so the next run sees the values from before it.";
/// The one global function beside the modules' namespaces.
pub static HELP_DOC: MemberDoc = MemberDoc {
    name: HELP,
    params: &[Param::positional(
        HELP_TOPIC,
        Type::Str,
        Fallback::Null,
        "A module, `<module>.<name>` for one call, or an MCP server, or every module when left out.",
    )],
    returns: Type::Str,
    replay_safe: true,
    read_first: false,
    page: HELP_INDEX,
};

/// Runs `code` for the agent `ctx` belongs to, holding its variables for the whole run, and stops
/// it once `timeout` has passed.
pub async fn run(ctx: &ToolContext, code: String, reset: bool, timeout: Duration) -> CodeOutput {
    run_with(ctx, modules(ctx), code, reset, timeout).await
}

/// [`run`] with no module but the session's MCP servers.
pub async fn run_mcp(
    ctx: &ToolContext,
    code: String,
    reset: bool,
    timeout: Duration,
) -> CodeOutput {
    let modules = async { Some(vec![mcp_module(ctx).await?]) };
    run_with(ctx, modules, code, reset, timeout).await
}

async fn run_with(
    ctx: &ToolContext,
    modules: impl Future<Output = Option<Vec<Arc<dyn HostModule>>>>,
    code: String,
    reset: bool,
    timeout: Duration,
) -> CodeOutput {
    let started = Instant::now();
    let Some(modules) = modules.await else {
        return CodeOutput {
            code,
            outcome: CodeOutcome::Cancelled,
            ..CodeOutput::default()
        };
    };
    let mut lease = ReplLease::acquire(ctx.code.repl()).await;
    let record = run_record(ctx);
    let forgotten = lease.take_forgotten() && !reset && record.is_none();
    if reset {
        lease.keep(None);
    }
    let Some(runner) = installed() else {
        return no_runner(code);
    };
    let gateway = Gateway::new(ctx.clone(), modules);
    let host: Arc<dyn ScriptHost> = Arc::new(gateway.clone());
    let running = runner.run(ScriptRun {
        code: code.clone(),
        host,
        state: lease,
        cancel: gateway.cancel(),
        reset,
        timeout: Some(timeout),
        record,
    });
    let (outcome, timed_out) = until_deadline(ctx, &gateway, running, timeout).await;
    gateway.close_record().await;
    let notes: Vec<String> = [
        forgotten.then(|| GONE_NOTE.to_owned()),
        outcome.note.map(note_text),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut output = match outcome.output {
        Some(output) => gateway.ended(code, output),
        None => stopped(code, timed_out.then_some(timeout)),
    };
    output.calls = gateway.finish();
    output.external = outcome.external;
    output.duration_ms = Some(elapsed_ms(started));
    output.state_note = (!notes.is_empty()).then(|| notes.join(" "));
    output
}

/// Resumes the stored `code` run `run_id` a crash cut off, from its journal, for the call `ctx`
/// serves: `code` is the snippet that call was given. It stops at the run's `deadline`, and a run
/// whose deadline has passed ends as timed out without starting.
pub async fn resume(
    ctx: &ToolContext,
    state_dir: StateDir,
    run_id: String,
    code: String,
    deadline: Option<&RunDeadline>,
) -> CodeOutput {
    let started = Instant::now();
    let Some(runner) = installed() else {
        return no_runner(code);
    };
    let remaining = deadline.map_or(Duration::MAX, RunDeadline::remaining);
    let timeout = deadline.map(|deadline| deadline.timeout);
    if remaining.is_zero() {
        return stopped(code, timeout);
    }
    let Some(modules) = modules(ctx).await else {
        return stopped(code, None);
    };
    let gateway = Gateway::new(ctx.clone(), modules);
    let running = runner.resume(ScriptResume {
        state_dir,
        run_id,
        code: code.clone(),
        host: Arc::new(gateway.clone()),
        cancel: gateway.cancel(),
    });
    let (outcome, timed_out) = until_deadline(ctx, &gateway, running, remaining).await;
    gateway.close_record().await;
    let mut output = match outcome.output {
        Some(output) => gateway.ended(code, output),
        None => stopped(code, timeout.filter(|_| timed_out)),
    };
    output.calls = gateway.finish();
    output.external = outcome.external;
    output.duration_ms = Some(elapsed_ms(started));
    output
}

/// Runs `running` until `timeout` passes, when its gateway expires it: what it came to, and
/// whether its deadline stopped it rather than the user.
async fn until_deadline(
    ctx: &ToolContext,
    gateway: &Gateway,
    running: RunFuture,
    timeout: Duration,
) -> (ScriptOutcome, bool) {
    let timed_out = AtomicBool::new(false);
    let outcome = future::or(running, async {
        Timer::after(timeout).await;
        timed_out.store(!ctx.cancel.is_cancelled(), Ordering::Relaxed);
        gateway.expire();
        future::pending().await
    })
    .await;
    (outcome, timed_out.into_inner())
}

/// A run that stopped before it settled: timed out after `timeout` when its deadline stopped it,
/// cancelled otherwise.
fn stopped(code: String, timeout: Option<Duration>) -> CodeOutput {
    CodeOutput {
        code,
        outcome: match timeout {
            Some(timeout) => CodeOutcome::TimedOut {
                after_secs: timeout.as_secs(),
            },
            None => CodeOutcome::Cancelled,
        },
        ..CodeOutput::default()
    }
}

fn no_runner(code: String) -> CodeOutput {
    CodeOutput {
        code,
        outcome: CodeOutcome::Unavailable {
            message: NO_RUNNER.to_owned(),
        },
        ..CodeOutput::default()
    }
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// The modules a run reaches, in the order its names resolve. A run started while MCP servers are
/// still making their first connection waits for them, so its names cover every server that comes
/// up; `None` when the run was cancelled first.
async fn modules(ctx: &ToolContext) -> Option<Vec<Arc<dyn HostModule>>> {
    let mcp = mcp_module(ctx).await?;
    let mut modules = builtin_modules(ctx);
    if ctx.is_incognito() {
        modules.push(mcp);
        return Some(modules);
    }
    let after_messaging = modules
        .iter()
        .position(|module| module.doc().namespace == MESSAGING_MODULE)
        .map_or(0, |index| index + 1);
    modules.insert(after_messaging, mcp);
    let taken = modules
        .iter()
        .flat_map(|module| module.namespaces())
        .collect();
    modules.push(apps::module(taken, ctx.space.clone()).await);
    Some(modules)
}

async fn mcp_module(ctx: &ToolContext) -> Option<Arc<dyn HostModule>> {
    let Some(session) = &ctx.mcp else {
        return Some(Arc::new(AbsentModule::new(&MCP_DOC, NO_MCP)));
    };
    if session.connecting() && ctx.cancel.race(session.ready()).await.is_err() {
        return None;
    }
    let session = session
        .clone()
        .with_read_only_vouches(Arc::clone(&ctx.permissions));
    Some(Arc::new(McpModule::new(session)))
}

pub(crate) fn builtin_modules(ctx: &ToolContext) -> Vec<Arc<dyn HostModule>> {
    if ctx.is_incognito() {
        return vec![Arc::new(HistoryModule::for_session(ctx))];
    }
    let mut modules: Vec<Arc<dyn HostModule>> = vec![
        Arc::new(HistoryModule::for_session(ctx)),
        Arc::new(BoardModule::for_session(ctx)),
        Arc::new(MessagingModule::for_session(ctx)),
        Arc::new(DecisionsModule::new(ctx.permissions.decisions())),
        Arc::new(ModelsModule),
        Arc::new(EmbeddingsModule::for_session()),
        Arc::new(ToolModule::image(ctx)),
        Arc::new(ToolModule::render(ctx)),
        Arc::new(ToolModule::sheet(ctx)),
        Arc::new(ToolModule::drawing(ctx)),
        Arc::new(ToolModule::graph(ctx)),
        Arc::new(ToolModule::typst(ctx)),
        Arc::new(ToolModule::pdf(ctx)),
        Arc::new(ToolModule::docs(ctx)),
        Arc::new(ToolModule::host(ctx)),
        super::hooks::module(ctx),
        Arc::new(ToolModule::browser(ctx)),
        Arc::new(ToolModule::computer(ctx)),
        super::integrations::module(),
    ];
    if ctx.config.builtin_skills.pstack {
        modules.push(Arc::new(PstackModule));
    }
    modules
}

/// Where a run of a stored conversation is kept; `None` for an ephemeral or unsaved one, and for
/// a learner's or dreamer's, whose conversation lives in memory only and whose session may be gone.
fn run_record(ctx: &ToolContext) -> Option<RunRecord> {
    if ctx.config.background_run {
        return None;
    }
    let session = ctx.session_id.as_ref()?;
    let tool_use_id = ctx.tool_use_id.clone()?;
    let state_dir = StateDir::resolve()
        .ok()
        .filter(|state| !state.is_ephemeral())?;
    Some(RunRecord {
        state_dir,
        session_id: session.id(),
        conversation: ctx.code.conversation_with(&tool_use_id),
        tool_use_id,
    })
}

fn note_text(note: ReplNote) -> String {
    match note {
        ReplNote::RestoreFailed => RESTORE_FAILED_NOTE.to_owned(),
        ReplNote::RunDiscarded => RUN_DISCARDED_NOTE.to_owned(),
        ReplNote::TooLarge { bytes } => format!(
            "Stored values grew to {bytes} bytes, more than runs may keep, and were dropped. The next run starts empty. Keep large results out of `store()`."
        ),
    }
}

fn finished(code: String, output: ScriptOutput) -> CodeOutput {
    let ScriptOutput {
        status,
        result,
        mut stdout,
        stderr,
        exception,
        diagnostic,
        unobserved,
        stdout_truncated,
        stderr_truncated,
        ..
    } = output;
    if !stderr.is_empty() {
        if !stdout.is_empty() && !stdout.ends_with('\n') {
            stdout.push('\n');
        }
        stdout.push_str(&stderr);
    }
    let with_diagnostic = |message: String| match &diagnostic {
        Some(diagnostic) if !message.is_empty() => format!("{message}\n{diagnostic}"),
        Some(diagnostic) => diagnostic.clone(),
        None => message,
    };
    let outcome = match status {
        ScriptStatus::Completed => CodeOutcome::Completed,
        ScriptStatus::Exception => {
            let exception = exception.unwrap_or_default();
            CodeOutcome::Raised {
                kind: exception.kind,
                message: with_diagnostic(exception.message),
                code: exception.code,
                suggestions: exception.suggestions,
            }
        }
        ScriptStatus::Rejected => CodeOutcome::Rejected {
            message: with_diagnostic(exception.map(|e| e.message).unwrap_or_default()),
        },
        ScriptStatus::Limited => CodeOutcome::Limited {
            message: with_diagnostic(String::new()),
        },
        ScriptStatus::Unavailable => CodeOutcome::Unavailable {
            message: with_diagnostic(String::new()),
        },
    };
    CodeOutput {
        code,
        calls: Vec::new(),
        stdout,
        result: rendered(&result),
        outcome,
        unobserved,
        printed_truncated: stdout_truncated || stderr_truncated,
        ..CodeOutput::default()
    }
}

fn rendered(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        value => serde_json::to_string_pretty(value).ok(),
    }
}

/// Whether, and as what, a planned call asks before it runs. Only the gateway can make a call that
/// asks nothing, and only for the `decisions` and `embeddings` modules, whose answers are data
/// that grants nothing from an engine the user set up.
pub struct Permission(Option<Box<Enforcement>>);

struct Enforcement {
    key: ToolKey,
    intent: PermissionIntent,
    identity: Option<(PermissionSubject, PermissionExecutorKind)>,
    context: Option<String>,
}

impl Permission {
    /// A call that asks nothing, which only this module's own modules may plan.
    pub(super) fn none() -> Self {
        Self(None)
    }

    pub fn ask(
        key: ToolKey,
        intent: PermissionIntent,
        identity: Option<(PermissionSubject, PermissionExecutorKind)>,
    ) -> Self {
        Self(Some(Box::new(Enforcement {
            key,
            intent,
            identity,
            context: None,
        })))
    }

    /// Whether the user vouched that the MCP tool this call runs changes nothing. A vouch
    /// admits the call to plan mode and read-only agents and changes nothing else.
    fn vouched_read_only(&self, permissions: &PermissionManager) -> bool {
        self.0
            .as_ref()
            .and_then(|enforcement| enforcement.identity.as_ref())
            .is_some_and(|(subject, _)| {
                matches!(subject, PermissionSubject::Mcp { .. })
                    && permissions.vouches_read_only(subject)
            })
    }

    /// What a prompt for a call that asks as a native tool says under the call itself, such as
    /// whose history it reads.
    pub fn with_context(mut self, context: String) -> Self {
        if let Some(enforcement) = &mut self.0 {
            enforcement.context = Some(context);
        }
        self
    }
}

/// One run's host: what its names resolve to, and the calls it made.
#[derive(Clone)]
pub(super) struct Gateway(Arc<Inner>);

struct Inner {
    /// The run's context. Its token is the user stopping the run, which tells a cancelled run from
    /// one that timed out.
    ctx: ToolContext,
    /// Fires at the run's deadline; `None` once fired.
    deadline: Mutex<Option<CancelTrigger>>,
    /// What the run and every call it makes stop on: the user stopping it or its deadline.
    cancel: CancelToken,
    modules: Vec<Arc<dyn HostModule>>,
    calls: Mutex<Vec<CodeCall>>,
    /// What each call that succeeded handed the snippet, kept for the run so the card can tell a
    /// print of it from output of the snippet's own.
    answers: Mutex<Vec<Answer>>,
    /// The run's change record, `None` until a call that could change files is let through.
    record: AsyncMutex<Option<Recording>>,
    /// What the run's hosted calls left for the calls after them.
    hosted: HostedRun,
}

impl Gateway {
    pub(super) fn new(ctx: ToolContext, modules: Vec<Arc<dyn HostModule>>) -> Self {
        let (deadline, cancel) = ctx.cancel.child();
        Self(Arc::new(Inner {
            ctx,
            deadline: Mutex::new(Some(deadline)),
            cancel,
            modules,
            calls: Mutex::new(Vec::new()),
            answers: Mutex::new(Vec::new()),
            record: AsyncMutex::new(None),
            hosted: HostedRun::default(),
        }))
    }

    pub(super) fn cancel(&self) -> CancelToken {
        self.0.cancel.clone()
    }

    /// Stops the run and every call still going, as its deadline does.
    pub(super) fn expire(&self) {
        let deadline = self
            .0
            .deadline
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(deadline) = deadline {
            deadline.cancel();
        }
    }

    /// What the run's card says beside its header while the run goes on; empty clears it.
    fn annotate(&self, annotation: String) {
        if let Some(id) = self.0.ctx.tool_use_id.clone() {
            self.0
                .ctx
                .event_tx
                .try_send(AgentEvent::ToolAnnotation { id, annotation });
        }
    }

    /// The module that defines `name` as `kind`.
    fn defining(&self, name: &str, kind: &ScriptName) -> Option<&Arc<dyn HostModule>> {
        self.0
            .modules
            .iter()
            .find(|module| module.global(name).as_ref() == Some(kind))
    }

    /// What a run that ended on its own shows and says.
    fn ended(&self, code: String, output: ScriptOutput) -> CodeOutput {
        let (printed_repeats, result_repeats) = self.repeats(&output);
        CodeOutput {
            printed_repeats,
            result_repeats,
            ..finished(code, self.with_rejection_hints(output))
        }
    }

    /// A rejected snippet's type errors, followed by what the modules can say about them.
    fn with_rejection_hints(&self, mut output: ScriptOutput) -> ScriptOutput {
        let Some(errors) = output
            .exception
            .as_ref()
            .filter(|_| output.status == ScriptStatus::Rejected)
            .map(|exception| exception.message.as_str())
        else {
            return output;
        };
        let mut hints: Vec<String> = self
            .0
            .modules
            .iter()
            .flat_map(|module| module.rejection_hints(errors))
            .chain(unknown_names(errors).filter_map(renamed))
            .chain(nested_modules(errors).map(called_directly))
            .chain(
                errors
                    .contains(NEVER_TYPE)
                    .then(|| EMPTY_ARRAY_HINT.to_owned()),
            )
            .collect();
        hints.dedup();
        if !hints.is_empty() {
            output.diagnostic = Some(hints.join("\n"));
        }
        output
    }

    /// Opens the one record that covers the whole run, before the first permitted call that could
    /// change files, so a run that makes none leaves no record behind. An `Err` names why the call
    /// must not run.
    async fn open_record(&self, read_only: bool) -> Result<(), String> {
        if read_only {
            return Ok(());
        }
        let mut record = self.0.record.lock().await;
        if record.is_some() {
            return Ok(());
        }
        let ctx = &self.0.ctx;
        let call_id = ctx.tool_use_id.clone().unwrap_or_default();
        let mut opened = change_recording::begin(ctx, &call_id, |_| {
            change_recording::whole_workspace(ToolEffect::Unknown)
        })
        .await?;
        opened.start();
        *record = Some(opened);
        Ok(())
    }

    async fn close_record(&self) {
        let record = self.0.record.lock().await.take();
        if let Some(record) = record {
            record.finish(&self.0.ctx.event_tx).await;
        }
    }

    /// The calls the run made, any still running settled as unfinished.
    pub(super) fn finish(&self) -> Vec<CodeCall> {
        let mut calls = mem::take(&mut *self.calls());
        for call in calls.iter_mut().filter(|call| !call.status.is_terminal()) {
            call.status = CodeCallStatus::Error;
            call.error = Some(UNFINISHED.to_owned());
            call.failure = Some(ToolFailure::Cancelled);
        }
        calls
    }

    fn calls(&self) -> MutexGuard<'_, Vec<CodeCall>> {
        self.0.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn answers(&self) -> MutexGuard<'_, Vec<Answer>> {
        self.0
            .answers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The call at `index` handed the snippet `value`.
    fn answered(&self, index: usize, value: Value) -> ScriptReply {
        self.answers().push((index, value.clone()));
        Ok(value)
    }

    /// Which calls the run's printed output and ending value only repeat.
    pub(super) fn repeats(&self, output: &ScriptOutput) -> (Vec<usize>, Option<usize>) {
        let answers = mem::take(&mut *self.answers());
        let printed = match output.stderr.is_empty() {
            true => printed_repeats(&output.stdout, &answers),
            false => Vec::new(),
        };
        (printed, result_repeats(&output.result, &answers))
    }

    fn begin(&self, module: &str, mut call: CodeCall) -> usize {
        call.module = Some(module.to_owned());
        let index = {
            let mut calls = self.calls();
            calls.push(call.clone());
            calls.len() - 1
        };
        self.publish(index, call);
        index
    }

    /// Ends the call at `index` as `ending` says, timed from `started`, and tells telemetry.
    fn settle(&self, index: usize, started: Instant, ending: Ending) {
        let call = {
            let mut calls = self.calls();
            let Some(call) = calls.get_mut(index) else {
                return;
            };
            let Ending {
                status,
                failure,
                output,
                mut interactions,
                error,
                from_server,
                hosted,
            } = ending;
            call.status = status;
            call.failure = failure;
            call.refusal = error
                .as_deref()
                .filter(|_| !from_server)
                .and_then(|error| self.0.ctx.space.refusal_in(error))
                .map(Box::new);
            call.error = error;
            call.hosted = hosted;
            call.output = output.map(|mut output| {
                interactions.append(&mut output.interactions);
                excerpt(&mut output);
                output
            });
            call.interactions = interactions;
            call.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            call.clone()
        };
        if call.hosted.is_none() && !self.0.ctx.is_incognito() {
            report(&call);
        }
        self.publish(index, call);
    }

    /// A hosted tool has started: its row takes the card the tool introduced itself with, so the
    /// header and body it draws on its own show while it works, and the tool's summary as its
    /// title when `retitle`.
    fn started(&self, index: usize, start: &ToolStartEvent, retitle: bool) {
        let call = {
            let mut calls = self.calls();
            let Some(call) = calls.get_mut(index) else {
                return;
            };
            if retitle && !start.summary.is_empty() {
                call.title = Some(start.summary.clone());
            }
            let card = call
                .hosted
                .get_or_insert_with(|| Box::new(HostedResult::pending(&start.tool)));
            card.effect = start.effect;
            card.input.clone_from(&start.input);
            card.annotation.clone_from(&start.annotation);
            call.clone()
        };
        self.publish(index, call);
    }

    /// The card the hosted tool at `index` has shown so far.
    fn hosted_card(&self, index: usize, tool: &str) -> HostedResult {
        self.calls()
            .get(index)
            .and_then(|call| call.hosted.as_deref().cloned())
            .unwrap_or_else(|| HostedResult::pending(tool))
    }

    /// The call at `index` again, once let through: a row a watcher marked as waiting on the
    /// user's answer reads as running from here.
    fn republish(&self, index: usize) {
        let call = self.calls().get(index).cloned();
        if let Some(call) = call {
            self.publish(index, call);
        }
    }

    fn publish(&self, index: usize, call: CodeCall) {
        let Some(id) = self.0.ctx.tool_use_id.clone() else {
            return;
        };
        let _ = self
            .0
            .ctx
            .event_tx
            .send(AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
                id,
                index,
                call,
            })));
    }

    /// The context a call runs under: the run's, with the call's own id, stopped with the run.
    fn child(&self, index: usize) -> ToolContext {
        let ctx = &self.0.ctx;
        let mut child = ctx.clone();
        child.cancel = self.cancel();
        child.tool_use_id = Some(child_tool_use_id(ctx.tool_use_id.as_deref(), index));
        child.local_root_tool_use_id = ctx
            .local_root_tool_use_id
            .clone()
            .or_else(|| ctx.tool_use_id.clone());
        child
    }

    /// Refuses a call once the run has used its tool calls, before it shows as a row or counts.
    /// A host call counts as one of `code`'s, never as a read tool's.
    fn within_allowance(&self) -> Result<(), ScriptError> {
        match self.0.ctx.call_allowance.refusal(CODE_TOOL_NAME) {
            Some(refusal) => Err(ScriptError::new(ScriptErrorKind::Permission, refusal)
                .with_code(ErrorCode::CallLimit)),
            None => Ok(()),
        }
    }

    /// Shows a call `module` planned as a row, holds it to the session's mode, the plugins' tool
    /// guards and permissions, and runs it once it is let through, for at most `timeout`.
    async fn execute(
        self,
        module: &str,
        plan: HostCallPlan,
        timeout: Option<Duration>,
    ) -> ScriptReply {
        let HostCallPlan {
            row,
            permission,
            read_only,
            run,
        } = plan;
        self.within_allowance()?;
        let name = row.qualified_name();
        let guarded = guard_name(module, &row.server, &row.tool);
        let input = row.input.clone();
        let picked = module == MCP_MODULE && self.0.ctx.permissions.picked(&row.server);
        let index = self.begin(module, row);
        let mut child = self.child(index);
        let started = Instant::now();
        let authorized = authorize(
            &child, &name, guarded, &input, permission, read_only, picked,
        )
        .await;
        if let Err(error) = authorized {
            return self.refused(index, started, error);
        }
        self.republish(index);
        if let Err(message) = self.open_record(read_only).await {
            return self.failed(
                index,
                started,
                CallFailure::new(ToolFailure::Other, message),
            );
        }
        let timeout = CallTimeout::arm(timeout, &mut child);
        match within(timeout, future::ready(()), run(child)).await {
            Ok(Ok((output, value))) => self.succeeded(index, started, output, value),
            Ok(Err(failure)) => self.failed(index, started, failure),
            Err(after) => {
                let message = timed_out(&self.called_as(index), after);
                self.expired(index, started, message, None)
            }
        }
    }

    /// The module that answers `call`, unless the call names nothing defined or a namespace that
    /// cannot answer now.
    fn owner(&self, call: &ScriptCall) -> Result<&Arc<dyn HostModule>, ScriptError> {
        let module = self.definer(call)?;
        if call.namespace.as_deref() == Some(module.doc().namespace)
            && let Some(reason) = module.unavailable()
        {
            return Err(ScriptError::new(ScriptErrorKind::Runtime, reason)
                .with_code(ErrorCode::Unavailable));
        }
        Ok(module)
    }

    /// The module that defines what `call` names, whether or not it can answer now.
    fn definer(&self, call: &ScriptCall) -> Result<&Arc<dyn HostModule>, ScriptError> {
        let owner = match &call.namespace {
            Some(namespace) => self.defining(namespace, &ScriptName::Namespace),
            None => self.defining(&call.name, &ScriptName::Function),
        };
        let Some(module) = owner else {
            let name = call.namespace.as_deref().unwrap_or(&call.name);
            let message = renamed(name).unwrap_or_else(|| format!("`{name}` is not defined"));
            return Err(
                ScriptError::new(ScriptErrorKind::Name, message).with_code(ErrorCode::NotFound)
            );
        };
        Ok(module)
    }

    /// The call at `index` as the snippet wrote it.
    fn called_as(&self, index: usize) -> String {
        self.calls()
            .get(index)
            .map(|call| call.called_as.clone())
            .unwrap_or_default()
    }

    /// Runs a registered tool for a module call through tool dispatch, which holds it to the
    /// session's mode, asks under the tool's own rules and records what it changes, as it would a
    /// call the model made. The row keeps the tool's own result for its card and the ledger.
    /// `timeout` counts from the tool's start, which follows its permission prompt.
    async fn run_tool(
        self,
        module: &str,
        plan: ToolCallPlan,
        timeout: Option<Duration>,
    ) -> ScriptReply {
        let ToolCallPlan { row, tool, input } = plan;
        let name = row.called_as.clone();
        let index = match self.begin_tool(module, row, tool, &input) {
            Ok(index) => index,
            Err(reply) => return reply,
        };
        let started = Instant::now();
        match self
            .hosted(index, started, tool, &input, timeout, Hosting::Call)
            .await
        {
            Ok(answer) => self.settle_hosted(index, started, &name, answer),
            Err(reply) => reply,
        }
    }

    /// Starts a durable call's work as [`Self::run_tool`] runs a tool, reports the handle its
    /// answer holds to `reported`, then waits on `module` for the outcome. The row runs until the
    /// outcome settles it, and `timeout` bounds only the wait.
    async fn run_durable(
        self,
        module: Arc<dyn HostModule>,
        plan: DurablePlan,
        reported: Started,
    ) -> ScriptReply {
        let DurablePlan {
            call,
            start: ToolCallPlan { row, tool, input },
            handle,
        } = plan;
        let name = row.called_as.clone();
        let index = match self.begin_tool(module.doc().namespace, row, tool, &input) {
            Ok(index) => index,
            Err(reply) => return reply,
        };
        let started = Instant::now();
        let answer = match self
            .hosted(index, started, tool, &input, None, Hosting::Call)
            .await
        {
            Ok(answer) => answer,
            Err(reply) => return reply,
        };
        if answer.failure.is_some() {
            return self.settle_hosted(index, started, &name, answer);
        }
        let Some(handle) = answer.structured.as_ref().and_then(handle) else {
            let message = format!("`{name}` {NO_HANDLE}");
            return self.failed(
                index,
                started,
                CallFailure::new(ToolFailure::Other, message),
            );
        };
        reported.report(handle.clone());
        if let Some(row) = self.calls().get_mut(index) {
            row.hosted = answer.card;
        }
        self.republish(index);
        self.wait_out(module, index, started, &call, handle).await
    }

    /// Waits again on the durable call a resume found started with `handle`, in a row marked
    /// resumed. The start was let through before, so nothing is asked or counted again.
    async fn rejoin(
        self,
        module: Arc<dyn HostModule>,
        plan: DurablePlan,
        handle: Value,
    ) -> ScriptReply {
        let DurablePlan {
            call,
            start: ToolCallPlan { mut row, tool, .. },
            ..
        } = plan;
        row.title = Some(format!("{}{RESUMED_SUFFIX}", row.called_as));
        row.hosted = Some(Box::new(HostedResult::pending(tool)));
        let index = self.begin(module.doc().namespace, row);
        self.wait_out(module, index, Instant::now(), &call, handle)
            .await
    }

    /// Waits on `module` for the outcome of the durable `call` at `index`, for at most its
    /// timeout from now, then settles the row with the answer of the read the module names, run
    /// through tool dispatch so it is screened. A read its tool marked lost waits again after a
    /// growing pause, within the same deadline; any other failure settles the row. A wait that
    /// times out leaves the work running.
    async fn wait_out(
        &self,
        module: Arc<dyn HostModule>,
        index: usize,
        started: Instant,
        call: &ScriptCall,
        handle: Value,
    ) -> ScriptReply {
        let deadline = call.timeout.map(|after| Instant::now() + after);
        let remaining =
            || deadline.map(|deadline| deadline.saturating_duration_since(Instant::now()));
        let name = self.called_as(index);
        let card = || self.calls().get(index).and_then(|row| row.hosted.clone());
        let mut backoff = None;
        loop {
            if remaining().is_some_and(|left| left.is_zero()) {
                let message = wait_timed_out(&name, call.timeout.unwrap_or_default());
                return self.expired(index, started, message, card());
            }
            let mut child = self.child(index);
            let timeout = CallTimeout::arm(remaining(), &mut child);
            let waiting = async {
                if let Some(pause) = backoff {
                    let _ = child.cancel.race(Timer::after(pause)).await;
                }
                module.wait(&child, call, handle.clone()).await
            };
            let waited = within(timeout, future::ready(()), waiting).await;
            let read = match waited {
                Ok(Ok(read)) => read,
                Ok(Err(error)) => {
                    self.settle(
                        index,
                        started,
                        Ending {
                            status: CodeCallStatus::Error,
                            failure: Some(ToolFailure::Other),
                            error: Some(error.message.clone()),
                            hosted: card(),
                            ..Ending::default()
                        },
                    );
                    return Err(error);
                }
                Err(after) => {
                    let message = wait_timed_out(&name, call.timeout.unwrap_or(after));
                    return self.expired(index, started, message, card());
                }
            };
            let answer = match self
                .hosted(
                    index,
                    started,
                    read.tool,
                    &read.input,
                    remaining(),
                    Hosting::Outcome {
                        limit: call.timeout,
                    },
                )
                .await
            {
                Ok(answer) => answer,
                Err(reply) => return reply,
            };
            if !answer.lost {
                return self.settle_hosted(index, started, &name, answer);
            }
            backoff = Some(backoff.map_or(LOST_READ_BACKOFF_FIRST, |pause: Duration| {
                (pause * 2).min(LOST_READ_BACKOFF_MOST)
            }));
        }
    }

    /// Shows a call of `module` that `tool` answers as a row, unless the run has used its calls,
    /// or the session's space or read-only mode refuses it, when its reply is the refusal.
    fn begin_tool(
        &self,
        module: &str,
        mut row: CodeCall,
        tool: &'static str,
        input: &Value,
    ) -> Result<usize, ScriptReply> {
        self.within_allowance().map_err(Err)?;
        let guarded = guard_name(module, &row.server, &row.tool);
        let mut refusal = within_space(&self.0.ctx, &guarded).err();
        if self.0.ctx.policy().is_read_only() && changes_state(&self.0.ctx, tool, input) {
            refusal.get_or_insert_with(|| {
                ScriptError::new(
                    ScriptErrorKind::Permission,
                    format!("{READ_ONLY_TOOL_RESTRICTED}: {}", row.called_as),
                )
            });
        }
        if let Some(error) = refusal {
            let index = self.begin(module, row);
            return Err(self.refused(index, Instant::now(), error));
        }
        row.title = Some(self.0.ctx.registry.resolve_header(
            tool,
            input,
            &self.0.ctx.permissions.project_cwd(),
        ));
        row.hosted = Some(Box::new(HostedResult::pending(tool)));
        Ok(self.begin(module, row))
    }

    /// Runs `tool` with `input` through tool dispatch for the row at `index`, for at most
    /// `timeout` from the tool's start, or from now for an outcome read, whose deadline counts its
    /// wait and any prompt: what it answered, or the reply of a call that ran past its timeout.
    async fn hosted(
        &self,
        index: usize,
        started: Instant,
        tool: &'static str,
        input: &Value,
        timeout: Option<Duration>,
        hosting: Hosting,
    ) -> Result<HostedAnswer, ScriptReply> {
        let (prompt, guarded) = self
            .calls()
            .get(index)
            .map(|row| {
                let module = row.module.as_deref().unwrap_or_default();
                let guarded = guard_name(module, &row.server, &row.tool);
                (prompt_action(&row.called_as, &row.input, None), guarded)
            })
            .unwrap_or_default();
        let hosted = HostedCall::new(tool, prompt)
            .guarded_as(guarded)
            .in_run(self.0.hosted.clone());
        let hosted = match hosting {
            Hosting::Call => hosted,
            Hosting::Outcome { .. } => hosted.covered(),
        };
        let retitle = hosting == Hosting::Call;
        let mut child = self.child(index);
        child.live_sink = None;
        child.hosted = Some(hosted.clone());
        let timeout = CallTimeout::arm(timeout, &mut child);
        let id = child.tool_use_id.clone().unwrap_or_default();
        let gateway = self.clone();
        let (begin_timer, timer_begun) = flume::bounded(1);
        let mut on_start = move |start: &ToolStartEvent| {
            let _ = begin_timer.try_send(());
            gateway.started(index, start, retitle);
        };
        let begun = async {
            if hosting == Hosting::Call && timer_begun.recv_async().await.is_err() {
                future::pending::<()>().await;
            }
        };
        // Boxed so this frame, and those of the waits that await it, hold no copy of the
        // dispatch's state: a debug build overflows a 2 MiB thread stack otherwise.
        let dispatched = within(
            timeout,
            begun,
            Box::pin(tool_dispatch::run_screened(
                &child.registry,
                child.mcp.as_ref(),
                id,
                tool,
                input,
                &child,
                Emit::Capture(&mut on_start),
            )),
        )
        .await;
        let (done, screened) = match dispatched {
            Ok(dispatched) => dispatched,
            Err(after) => {
                let card = Box::new(self.hosted_card(index, tool));
                let name = self.called_as(index);
                let message = match hosting {
                    Hosting::Call => timed_out(&name, after),
                    Hosting::Outcome { limit } => wait_timed_out(&name, limit.unwrap_or(after)),
                };
                return Err(self.expired(index, started, message, Some(card)));
            }
        };
        let failure = match (done.is_error, done.accounting.outcome) {
            (false, _) => None,
            (true, outcome) => Some(outcome.map_or(ToolFailure::Other, failure_of)),
        };
        let text = done.composed_model_output();
        let mut offered = hosted.take();
        let exited = offered.is_some()
            && matches!(&done.output, ToolOutput::Shell(shell) if shell.exit_code.is_some());
        if let (Some(Value::Object(fields)), Some(saved)) = (&mut offered, &done.output_ref)
            && fields.contains_key(OUTPUT_ID_FIELD)
        {
            fields.insert(OUTPUT_ID_FIELD.into(), saved.id.to_string().into());
        }
        let structured = offered.or_else(|| output_value(&done.output));
        let card = Some(Box::new(HostedResult {
            source: done.accounting.source.as_deref().map(str::to_owned),
            output: Some(done.output),
            annotation: done.annotation,
            ..self.hosted_card(index, tool)
        }));
        Ok(HostedAnswer {
            lost: failure.is_some() && hosted.is_lost(),
            failure,
            exited,
            text,
            screened,
            structured,
            card,
        })
    }

    /// Settles the row at `index`, the call `name`, with what its hosted tool answered: the
    /// snippet receives only what screening let through.
    fn settle_hosted(
        &self,
        index: usize,
        started: Instant,
        name: &str,
        answer: HostedAnswer,
    ) -> ScriptReply {
        let HostedAnswer {
            failure,
            exited,
            text,
            screened,
            structured,
            card,
            ..
        } = answer;
        let value = match screened {
            Screened::Withheld | Screened::Preview => Value::String(text.clone()),
            Screened::Cautioned => match structured {
                Some(Value::Object(mut fields)) => {
                    fields.insert(CAUTION_FIELD.into(), CONTENT_CAUTION.into());
                    Value::Object(fields)
                }
                _ => Value::String(text.clone()),
            },
            Screened::Quiet => structured.unwrap_or_else(|| Value::String(text.clone())),
        };
        let (status, error) = match failure.filter(|_| !exited) {
            None => {
                let size = serde_json::to_vec(&value).map_or(0, |bytes| bytes.len());
                if size <= MAX_RESULT_BYTES {
                    self.settle(
                        index,
                        started,
                        Ending {
                            status: match failure {
                                None => CodeCallStatus::Success,
                                Some(_) => CodeCallStatus::Error,
                            },
                            failure,
                            hosted: card,
                            ..Ending::default()
                        },
                    );
                    return self.answered(index, value);
                }
                (
                    CodeCallStatus::Error,
                    ScriptError::new(ScriptErrorKind::Runtime, too_large(name, size))
                        .with_code(ErrorCode::TooLarge),
                )
            }
            Some(ToolFailure::Denied) => (
                CodeCallStatus::Refused,
                ScriptError::new(ScriptErrorKind::Permission, text).with_code(ErrorCode::Denied),
            ),
            Some(failure) => (
                CodeCallStatus::Error,
                ScriptError::new(ScriptErrorKind::Runtime, text).with_code(failure),
            ),
        };
        self.settle(
            index,
            started,
            Ending {
                status,
                failure: failure.or(Some(ToolFailure::Other)),
                error: Some(error.message.clone()),
                hosted: card,
                ..Ending::default()
            },
        );
        Err(error)
    }

    /// `help()`: the modules and whether each can answer now, or one module's or call's page.
    /// Answered at once, with no row and nothing to approve.
    fn help(&self, call: &ScriptCall) -> ScriptReply {
        let Some(topic) = help_topic(call)? else {
            return Ok(Value::String(self.help_index()));
        };
        let (namespace, member) = split_topic(&topic);
        if let Some(module) = self.documented(namespace) {
            let doc = module.doc();
            let page = match member {
                None => {
                    self.0
                        .ctx
                        .code
                        .mark_read(doc.read_first().map(|member| doc.qualified(member)));
                    doc.module_help()
                }
                Some(member) => {
                    let member = doc.member(member).ok_or_else(|| {
                        ScriptError::new(ScriptErrorKind::Value, doc.no_member(member))
                            .with_code(ErrorCode::NotFound)
                            .with_suggestions(closest(member, doc.member_names()))
                    })?;
                    self.0
                        .ctx
                        .code
                        .mark_read(member.read_first.then(|| doc.qualified(member)));
                    doc.member_help(member)
                }
            };
            let mut page = match module.unavailable() {
                Some(reason) => format!("{page}\n\nNot available now: {reason}"),
                None => page,
            };
            if let Some(blocked) = self.blocked_in_space(doc) {
                page.push_str(&format!("\n\n{blocked}"));
            }
            return Ok(Value::String(page));
        }
        self.0
            .modules
            .iter()
            .find_map(|module| module.dynamic_help(&topic))
            .map(Value::String)
            .ok_or_else(|| {
                let namespaces = self.0.modules.iter().map(|module| module.doc().namespace);
                ScriptError::new(
                    ScriptErrorKind::Value,
                    format!("help() knows no topic `{topic}`; call help() for the modules"),
                )
                .with_code(ErrorCode::NotFound)
                .with_suggestions(closest(namespace, namespaces))
            })
    }

    /// The module whose own pages `help()` answers `namespace` from.
    fn documented(&self, namespace: &str) -> Option<&Arc<dyn HostModule>> {
        self.0
            .modules
            .iter()
            .find(|module| module.doc().namespace == namespace)
    }

    /// A read-first call this agent has not been shown the reference of throws with it instead of
    /// running, before any row, prompt or spend. It counts as read from then on, so the retry
    /// runs: the gate guides the model, it does not guard anything.
    fn unread(&self, doc: &ModuleDoc, call: &ScriptCall) -> Option<ScriptError> {
        if call.namespace.as_deref() != Some(doc.namespace) {
            return None;
        }
        let member = doc.member(&call.name).filter(|member| member.read_first)?;
        let qualified = doc.qualified(member);
        let code = &self.0.ctx.code;
        if code.has_read(&qualified) {
            return None;
        }
        code.mark_read([qualified]);
        Some(
            ScriptError::new(ScriptErrorKind::Runtime, doc.unread(member))
                .with_code(ErrorCode::ReadFirst),
        )
    }

    /// Refuses, in a row of its own, a call of a member `doc` lists that the session's space
    /// blocks, before the module looks at anything for it. The tool of a server or an app is held
    /// once its module planned it.
    fn blocked(&self, doc: &ModuleDoc, call: &ScriptCall) -> Option<ScriptError> {
        if call.namespace.as_deref() != Some(doc.namespace) {
            return None;
        }
        let member = doc.member(&call.name)?;
        let refusal = within_space(&self.0.ctx, &member_call(doc, member.name)).err()?;
        if let Err(spent) = self.within_allowance() {
            return Some(spent);
        }
        let index = self.begin(doc.namespace, unplanned_row(doc, call));
        self.refused(index, Instant::now(), refusal).err()
    }

    /// Hands on why `call` got no plan. A module that found the call refused by the session's
    /// space leaves a row, where the user can lift that; the model reads only what the call throws.
    /// A server that is unavailable may say why in its own words, which name no refusal.
    fn unplanned(&self, doc: &ModuleDoc, call: &ScriptCall, error: ScriptError) -> ScriptError {
        let ctx = &self.0.ctx;
        if error.code != Some(ErrorCode::Unavailable)
            && !ctx.call_allowance.is_spent()
            && ctx.space.refusal_in(&error.message).is_some()
        {
            let index = self.begin(doc.namespace, unplanned_row(doc, call));
            self.settle(
                index,
                Instant::now(),
                Ending {
                    status: CodeCallStatus::Refused,
                    error: Some(error.message.clone()),
                    ..Ending::default()
                },
            );
        }
        error
    }

    /// Which calls of the module `doc` describes the session's space blocks.
    fn blocked_in_space(&self, doc: &ModuleDoc) -> Option<String> {
        let space = self.0.ctx.space.shown();
        let blocked: Vec<&str> = doc
            .member_names()
            .filter(|member| {
                !space
                    .limits()
                    .allows(LimitPart::Tool, &member_call(doc, member))
            })
            .collect();
        (!blocked.is_empty()).then(|| format!("{BLOCKED_IN_SPACE}{}", blocked.join(", ")))
    }

    fn help_index(&self) -> String {
        let mut index = HELP_INDEX.to_owned();
        for module in &self.0.modules {
            let doc = module.doc();
            let mut state = module.unavailable().unwrap_or_else(|| AVAILABLE.to_owned());
            if let Some(blocked) = self.blocked_in_space(doc) {
                state.push_str(&format!("; {blocked}"));
            }
            let members: Vec<&str> = doc.member_names().collect();
            index.push_str(&format!(
                "\n- {}: {} ({state})",
                doc.namespace,
                members.join(", ")
            ));
            for line in module.index_lines() {
                index.push_str(&format!("\n  - {line}"));
            }
        }
        index
    }

    fn succeeded(
        &self,
        index: usize,
        started: Instant,
        output: McpOutput,
        value: Value,
    ) -> ScriptReply {
        let size = serde_json::to_vec(&value).map_or(0, |bytes| bytes.len());
        if size > MAX_RESULT_BYTES {
            let name = self
                .calls()
                .get(index)
                .map(|call| call.called_as.clone())
                .unwrap_or_default();
            let message = too_large(&name, size);
            return self
                .failed(
                    index,
                    started,
                    CallFailure::new(ToolFailure::Other, message).with_output(output),
                )
                .map_err(|error| error.with_code(ErrorCode::TooLarge));
        }
        self.settle(
            index,
            started,
            Ending {
                status: CodeCallStatus::Success,
                output: Some(output),
                ..Ending::default()
            },
        );
        self.answered(index, value)
    }

    fn failed(&self, index: usize, started: Instant, failure: CallFailure) -> ScriptReply {
        let error = ScriptError::new(ScriptErrorKind::Runtime, failure.error.clone())
            .with_code(failure.failure);
        self.settle(index, started, Ending::from(failure));
        Err(error)
    }

    fn refused(&self, index: usize, started: Instant, error: ScriptError) -> ScriptReply {
        let failure = match self.0.ctx.cancel.is_cancelled() {
            true => ToolFailure::Cancelled,
            false => ToolFailure::Denied,
        };
        self.settle(
            index,
            started,
            Ending {
                status: CodeCallStatus::Refused,
                failure: Some(failure),
                error: Some(error.message.clone()),
                ..Ending::default()
            },
        );
        Err(error.with_code(failure))
    }

    /// The call at `index` ran past its `withTimeout()`, as `message` says. A hosted call keeps
    /// its tool's `card`.
    fn expired(
        &self,
        index: usize,
        started: Instant,
        message: String,
        card: Option<Box<HostedResult>>,
    ) -> ScriptReply {
        let error =
            ScriptError::new(ScriptErrorKind::Runtime, message).with_code(ErrorCode::Timeout);
        self.settle(
            index,
            started,
            Ending {
                status: CodeCallStatus::Error,
                failure: Some(ToolFailure::Timeout),
                error: Some(error.message.clone()),
                hosted: card,
                ..Ending::default()
            },
        );
        Err(error)
    }
}

/// A timed call's limit, and the trigger of the token it runs on, which fires only once the limit
/// passed, so work the call handed its token to outlives a call that answered in time.
struct CallTimeout {
    after: Duration,
    trigger: CancelTrigger,
}

impl CallTimeout {
    /// Gives a timed call's `child` a token of its own, so its timeout stops it and nothing else.
    fn arm(after: Option<Duration>, child: &mut ToolContext) -> Option<Self> {
        let after = after?;
        let (trigger, cancel) = child.cancel.child();
        child.cancel = cancel;
        Some(Self { after, trigger })
    }
}

/// What `work` answers, or its limit once that has passed since `begun`. A call past its limit is
/// cancelled and gets [`TIMEOUT_GRACE`] to stop; what it answers then is dropped, so the timeout
/// settles it once.
async fn within<T>(
    timeout: Option<CallTimeout>,
    begun: impl Future<Output = ()>,
    work: impl Future<Output = T>,
) -> Result<T, Duration> {
    let Some(CallTimeout { after, trigger }) = timeout else {
        return Ok(work.await);
    };
    let mut work = pin!(work);
    let answered = future::or(async { Some(work.as_mut().await) }, async {
        begun.await;
        Timer::after(after).await;
        None
    })
    .await;
    if let Some(answer) = answered {
        trigger.disarm();
        return Ok(answer);
    }
    trigger.cancel();
    future::or(
        async {
            work.await;
        },
        async {
            Timer::after(TIMEOUT_GRACE).await;
        },
    )
    .await;
    Err(after)
}

fn timed_out(name: &str, after: Duration) -> String {
    format!(
        "`{name}` ran past its {} ms timeout and was cancelled",
        after.as_millis()
    )
}

fn wait_timed_out(name: &str, after: Duration) -> String {
    format!(
        "`{name}` waited past its {} ms timeout; the work it started goes on",
        after.as_millis()
    )
}

/// What a module call runs a hosted tool for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hosting {
    /// The call itself, whose tool's summary titles its row.
    Call,
    /// The read that ends a durable call's wait, covered by the start and under the row's title.
    /// It runs out the wait's `limit`, which a read past it reports.
    Outcome { limit: Option<Duration> },
}

/// What a hosted tool answered a module call, before the call's row settles.
struct HostedAnswer {
    failure: Option<ToolFailure>,
    /// A command the tool ran exited, so its value answers the snippet whatever its exit code,
    /// while the row shows the failure as the shell tool's card does.
    exited: bool,
    /// The tool failed because the service it reads could not answer it yet.
    lost: bool,
    text: String,
    screened: Screened,
    /// What the tool offered the snippet before screening.
    structured: Option<Value>,
    card: Option<Box<HostedResult>>,
}

/// How a call ended, as its row keeps it.
#[derive(Default)]
struct Ending {
    status: CodeCallStatus,
    failure: Option<ToolFailure>,
    output: Option<McpOutput>,
    interactions: Vec<McpInteraction>,
    error: Option<String>,
    /// As [`CallFailure::from_server`].
    from_server: bool,
    hosted: Option<Box<HostedResult>>,
}

impl From<CallFailure> for Ending {
    fn from(failure: CallFailure) -> Self {
        Self {
            status: CodeCallStatus::Error,
            failure: Some(failure.failure),
            output: failure.output.map(|output| *output),
            interactions: failure.interactions,
            error: Some(failure.error),
            from_server: failure.from_server,
            hosted: None,
        }
    }
}

fn too_large(name: &str, size: usize) -> String {
    format!(
        "the result of `{name}` is {size} bytes, more than the {MAX_RESULT_BYTES} a snippet can receive; ask the tool for less"
    )
}

/// The failure a hosted tool's ledger outcome stands for.
fn failure_of(outcome: LedgerOutcome) -> ToolFailure {
    match outcome {
        LedgerOutcome::Cancelled => ToolFailure::Cancelled,
        LedgerOutcome::Timeout => ToolFailure::Timeout,
        LedgerOutcome::Denied => ToolFailure::Denied,
        LedgerOutcome::NotFound => ToolFailure::NotFound,
        LedgerOutcome::InvalidInput => ToolFailure::InvalidInput,
        LedgerOutcome::Ok | LedgerOutcome::Other => ToolFailure::Other,
    }
}

impl ScriptHost for Gateway {
    fn call(&self, call: ScriptCall) -> ScriptInvocation {
        if call.namespace.is_none() && call.name == HELP {
            return ScriptInvocation::Ready(self.help(&call));
        }
        let module = match self.owner(&call) {
            Ok(module) => module,
            Err(error) => return ScriptInvocation::Ready(Err(error)),
        };
        let doc = module.doc();
        let refused = self.blocked(doc, &call).or_else(|| self.unread(doc, &call));
        if let Some(refusal) = refused {
            return ScriptInvocation::Ready(Err(refusal));
        }
        let namespace = doc.namespace;
        let timeout = call.timeout;
        let asked = call.clone();
        match module.prepare(&self.0.ctx, call) {
            Prepared::Answer(invocation) => invocation,
            Prepared::Plan(plan) => {
                let gateway = self.clone();
                ScriptInvocation::Deferred(Box::pin(async move {
                    let plan = plan.map_err(|error| gateway.unplanned(doc, &asked, error))?;
                    gateway.execute(namespace, *plan, timeout).await
                }))
            }
            Prepared::Later(plan) => {
                let gateway = self.clone();
                ScriptInvocation::Deferred(Box::pin(async move {
                    let plan = plan
                        .await
                        .map_err(|error| gateway.unplanned(doc, &asked, error))?;
                    gateway.execute(namespace, *plan, timeout).await
                }))
            }
            Prepared::Tool(plan) => {
                let gateway = self.clone();
                ScriptInvocation::Deferred(Box::pin(async move {
                    gateway.run_tool(namespace, *plan, timeout).await
                }))
            }
            Prepared::Durable(plan) => {
                debug_assert!(!self.replay_safe(&plan.call), "{DURABLE_REPLAY_SAFE}");
                let gateway = self.clone();
                let module = Arc::clone(module);
                ScriptInvocation::Durable(Box::new(move |reported| {
                    Box::pin(async move { gateway.run_durable(module, *plan, reported).await })
                }))
            }
        }
    }

    /// A module that cannot answer now, as messaging before a restarted session registered again,
    /// still waits: its wait tells what may pass from a refusal.
    fn reattach(&self, call: ScriptCall, handle: Value) -> ScriptInvocation {
        let module = match self.definer(&call) {
            Ok(module) => Arc::clone(module),
            Err(error) => return ScriptInvocation::Ready(Err(error)),
        };
        if let Some(refusal) = self.blocked(module.doc(), &call) {
            return ScriptInvocation::Ready(Err(refusal));
        }
        match module.prepare(&self.0.ctx, call) {
            Prepared::Durable(plan) => {
                let gateway = self.clone();
                ScriptInvocation::Deferred(Box::pin(async move {
                    gateway.rejoin(module, *plan, handle).await
                }))
            }
            Prepared::Plan(Err(error)) => ScriptInvocation::Ready(Err(error)),
            _ => ScriptInvocation::Ready(Err(ScriptError::new(
                ScriptErrorKind::Runtime,
                NOT_DURABLE,
            )
            .with_code(ErrorCode::Unavailable))),
        }
    }

    fn declarations(&self) -> String {
        declarations(&self.0.modules)
    }

    fn namespaces(&self) -> Vec<String> {
        let mut namespaces: Vec<String> = self
            .0
            .modules
            .iter()
            .flat_map(|module| module.namespaces())
            .collect();
        namespaces.sort();
        namespaces.dedup();
        namespaces
    }

    fn bindings(&self) -> BTreeMap<String, Value> {
        self.0
            .modules
            .iter()
            .flat_map(|module| module.bindings())
            .collect()
    }

    fn read(&self) -> Vec<String> {
        self.0.ctx.code.read_references()
    }

    fn resuming(&self, read: Vec<String>) {
        self.0.ctx.code.mark_read(read);
    }

    fn reached(&self, call: &ScriptCall, started: &BTreeMap<String, Value>) -> Option<String> {
        self.defining(call.namespace.as_deref()?, &ScriptName::Namespace)?
            .reached(call, started)
    }

    /// A module's exempt calls are its own namespace's: a server's or an app's tool may share one's
    /// name. A server's or an app's help page is its author's text.
    fn external(&self, call: &ScriptCall) -> bool {
        match call.namespace.as_deref() {
            Some(namespace) => self
                .documented(namespace)
                .is_none_or(|module| module.doc().is_external(&call.name)),
            None if call.name == HELP => help_topic(call)
                .ok()
                .flatten()
                .is_some_and(|topic| self.documented(split_topic(&topic).0).is_none()),
            None => true,
        }
    }

    /// Positional parameters come first, as the member's page lists them; a further object is its
    /// options, and trailing `null`s past the positional ones are arguments left out. A member
    /// without a page, such as an MCP tool, takes only the options object.
    fn javascript_call(
        &self,
        namespace: Option<&str>,
        name: &str,
        mut args: Vec<Value>,
    ) -> ScriptCall {
        let member = match namespace {
            None if name == HELP => Some(&HELP_DOC),
            None => None,
            Some(namespace) => self
                .defining(namespace, &ScriptName::Namespace)
                .filter(|module| module.doc().namespace == namespace)
                .and_then(|module| module.doc().member(name)),
        };
        let positional = member.map_or(0, |member| {
            member
                .params
                .iter()
                .filter(|param| !param.in_options())
                .count()
        });
        while args.len() > positional && args.last() == Some(&Value::Null) {
            args.pop();
        }
        let takes_options = args.len() > positional && args.last().is_some_and(Value::is_object);
        let kwargs = match takes_options.then(|| args.pop()).flatten() {
            Some(Value::Object(options)) => options,
            _ => Map::new(),
        };
        ScriptCall {
            namespace: namespace.map(str::to_owned),
            name: name.to_owned(),
            args,
            kwargs,
            timeout: None,
            key: None,
        }
    }

    fn replay_safe(&self, call: &ScriptCall) -> bool {
        match &call.namespace {
            None => call.name == HELP && HELP_DOC.replay_safe,
            Some(namespace) => self
                .defining(namespace, &ScriptName::Namespace)
                .is_some_and(|module| module.replay_safe(namespace, &call.name)),
        }
    }

    fn status(&self, status: &str) {
        self.annotate(status.to_owned());
    }
}

/// What `help()` was asked about, `None` for every module.
fn help_topic(call: &ScriptCall) -> Result<Option<String>, ScriptError> {
    text(&bind(HELP, HELP_PARAMS, call)?, HELP, HELP_TOPIC)
}

/// A help topic's namespace, and the member it names.
fn split_topic(topic: &str) -> (&str, Option<&str>) {
    match topic.split_once('.') {
        Some((namespace, member)) => (namespace, Some(member)),
        None => (topic, None),
    }
}

/// The names a type checker could not find, as `Cannot find name 'decide'.` reports each.
fn unknown_names(errors: &str) -> impl Iterator<Item = &str> {
    errors
        .split(UNKNOWN_NAME)
        .skip(1)
        .filter_map(|rest| rest.split_once('\'').map(|(name, _)| name))
}

/// The modules a snippet reached as a member of another namespace, as `mcp.graph` is reported:
/// `Property 'graph' does not exist on type 'Module'.`
fn nested_modules(errors: &str) -> impl Iterator<Item = &str> {
    let on_a_module = format!("{NOT_ON_TYPE}{MODULE_INTERFACE}'");
    errors
        .split(NO_PROPERTY)
        .skip(1)
        .filter_map(move |rest| rest.split_once(on_a_module.as_str()).map(|(name, _)| name))
        .filter(|name| MODULE_DOCS.iter().any(|doc| doc.namespace == *name))
}

pub(crate) fn called_directly(namespace: &str) -> String {
    format!(
        "`{namespace}` is a module of its own, not an MCP server. Call `{namespace}.<call>(...)` directly, never `{MCP_MODULE}.{namespace}.<call>(...)`."
    )
}

/// Whether a hosted tool would call `input` anything but a read. A read-only policy admits only
/// reads here, stricter than dispatch's gate: work an orchestrating call starts runs in the
/// session's mode, not the caller's, so such a call is no read. An input the tool cannot parse is
/// left for dispatch to refuse with its own reason.
fn changes_state(ctx: &ToolContext, tool: &str, input: &Value) -> bool {
    ctx.registry.get(tool).is_some_and(|entry| {
        !entry.vouched_read_only(&ctx.permissions)
            && entry.tool.parse(input).is_ok_and(|invocation| {
                entry.effect_for(invocation.as_ref()) != ToolEffect::ReadOnly
            })
    })
}

/// The name limits and tool guards know a module call by: `mcp:<server>.<tool>` for a server's
/// tool, `apps:<app>.<tool>` for an app's, and `<module>:<call>` for any other, such as
/// `history:search`.
pub(crate) fn guard_name(module: &str, server: &str, tool: &str) -> String {
    let with_server = module == MCP_MODULE || (module == APPS_MODULE && server != APPS_MODULE);
    match with_server {
        true => format!("{module}{GUARD_NAME_SEPARATOR}{server}{SEPARATOR}{tool}"),
        false => format!("{module}{GUARD_NAME_SEPARATOR}{tool}"),
    }
}

/// The row of a call its module planned none for. The tool of a server or an app takes one object
/// of options, and `doc` lists what any other call takes.
fn unplanned_row(doc: &ModuleDoc, call: &ScriptCall) -> CodeCall {
    let server = call.namespace.clone().unwrap_or_default();
    let listed = doc.member(&call.name).filter(|_| server == doc.namespace);
    CodeCall {
        tool: call.name.clone(),
        called_as: format!("{server}{SEPARATOR}{}", call.name),
        input: match listed {
            Some(member) => {
                bind(member.name, &member.param_names(), call).map_or(Value::Null, Value::Object)
            }
            None => Value::Object(call.kwargs.clone()),
        },
        server,
        ..CodeCall::default()
    }
}

/// The name limits and guards know a call of the `member` that `doc` lists by.
pub(crate) fn member_call(doc: &ModuleDoc, member: &str) -> String {
    format!("{}{GUARD_NAME_SEPARATOR}{member}", doc.namespace)
}

/// Refuses the module call a guard knows as `guarded` while the session's space is paused or its
/// limits block the call.
fn within_space(ctx: &ToolContext, guarded: &str) -> Result<(), ScriptError> {
    ctx.space
        .check(LimitPart::Tool, guarded)
        .map_err(|refusal| match refusal {
            Refusal::NotReadOnly { .. } => ScriptError::new(
                ScriptErrorKind::Permission,
                format!("{refusal}. {STARTS_PROGRAMS}"),
            ),
            refusal => refusal.into(),
        })
}

/// Why the session's mode refuses `name`, a call that changes something: plan mode and a
/// read-only policy do.
pub(super) fn mode_refusal(ctx: &ToolContext, name: &str) -> Option<ScriptError> {
    let refuse = |message: String| ScriptError::new(ScriptErrorKind::Permission, message);
    if ctx.mode.is_planning() {
        return Some(refuse(BLOCKED_IN_PLAN.to_owned()));
    }
    ctx.policy()
        .is_read_only()
        .then(|| refuse(format!("{READ_ONLY_TOOL_RESTRICTED}: {name}")))
}

/// Holds a call to the session's space, its mode and the plugins' tool guards, then asks as its
/// plan says. The space may change while the question is open, so it holds the call again after a
/// yes. The user consented to the calls of a `picked` MCP server, so no mode holds them and nobody
/// is asked.
async fn authorize(
    ctx: &ToolContext,
    name: &str,
    guarded: String,
    input: &Value,
    permission: Permission,
    read_only: bool,
    picked: bool,
) -> Result<(), ScriptError> {
    let refuse = |message: String| ScriptError::new(ScriptErrorKind::Permission, message);
    within_space(ctx, &guarded)?;
    let admitted = read_only || picked || permission.vouched_read_only(&ctx.permissions);
    if !admitted && let Some(refusal) = mode_refusal(ctx, name) {
        return Err(refusal);
    }
    guard_tool_call(ctx, || guarded.clone(), input)
        .await
        .map_err(|denial| refuse(denial.to_string()))?;
    let Some(enforcement) = permission.0 else {
        return Ok(());
    };
    let Enforcement {
        key,
        mut intent,
        identity,
        context,
    } = *enforcement;
    if picked {
        let refusal = ctx.permissions.refusal_unasked(
            &key,
            &intent.scopes,
            Some(&intent),
            input,
            identity,
            false,
            None,
        );
        return refusal.map_or(Ok(()), |refusal| Err(refuse(refusal.to_string())));
    }
    if let Some(refusal) = ctx.outside_read_roots(&intent) {
        return Err(refuse(refusal.to_owned()));
    }
    if matches!(key, ToolKey::Native(_)) {
        intent = intent.with_action(prompt_action(name, input, context.as_deref()));
    }
    intent.space_block = space_block(&ctx.space, &guarded);
    ctx.permissions
        .enforce_with_intent(
            &key,
            &intent,
            input,
            &ctx.event_tx,
            ctx.answers.as_deref(),
            ctx.tool_use_id.as_deref().unwrap_or_default(),
            &ctx.cancel,
            ctx.mode.plan_path(),
            identity,
            false,
        )
        .await
        .map_err(|error| refuse(error.to_string()))?;
    within_space(ctx, &guarded)
}

/// The call as the snippet made it, `history.read(ref="…", limit=5000)`, then the module's
/// context, so a prompt names what runs rather than the `code` tool around it.
fn prompt_action(name: &str, input: &Value, context: Option<&str>) -> String {
    let call = written_call(name, input);
    match context {
        Some(context) => format!("{call}\n{context}"),
        None => call,
    }
}

fn report(call: &CodeCall) {
    let tool_input = caudra_otel::logs_tool_details().then(|| call.input.to_string());
    let outcome = call.ledger_outcome();
    caudra_otel::emit::tool_result(&caudra_otel::emit::ToolResult {
        tool_name: &call.qualified_name(),
        tool_source: CALL_SOURCE,
        success: outcome == LedgerOutcome::Ok,
        duration: Duration::from_millis(call.duration_ms),
        error_type: error_type(outcome),
        tool_input: tool_input.as_deref(),
    });
}

/// Keeps what a card draws of `output` within [`MAX_CALL_DISPLAY_BYTES`].
fn excerpt(output: &mut McpOutput) {
    if output
        .structured
        .as_ref()
        .is_some_and(|value| value.to_string().len() > MAX_CALL_DISPLAY_BYTES)
    {
        output.structured = None;
    }
    let text = output.display_text();
    if text.len() <= MAX_CALL_DISPLAY_BYTES {
        return;
    }
    let mut end = MAX_CALL_DISPLAY_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    output.blocks = vec![McpBlock::Excerpt {
        text: format!("{}{EXCERPT_MARKER}", &text[..end]),
    }];
    output.structured = None;
}

#[cfg(test)]
mod tests {
    use caudra_config::decisions::{DecisionEndpoint, DecisionProtocol};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use caudra_config::decisions::{DecisionFeatures, DecisionsConfig};
    use caudra_config::limits::ModelUse;
    use caudra_config::spaces::SpaceContext;
    use caudra_config::{DefaultEffect, Effect, PermissionRule, PermissionsConfig};
    use caudra_decision::{
        Answer, ChoiceAnswer, DecisionEngine, DecisionError, DecisionRequest as EngineRequest,
        DecisionResponse, NoulAnswer, QuestionType, ScoreAnswer, Usage,
    };
    use caudra_providers::{ContentBlock, Message, Role};
    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId, SessionRef};
    use caudra_storage::spaces::limits::{ItemSet, Limits};
    use caudra_storage::spaces::{GENERAL, Space};
    use caudra_storage::tool_outputs::ToolOutputStore;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use caudra_workspace::RecordScope;
    use serde_json::{Map, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::agent::aside::ASIDE_TOOLS_SPENT;
    use crate::agent::change_recording::fixture::{FakeChanges, Step};
    use crate::agent::tool_dispatch::tests::background_shell;
    use crate::code::CodeSession;
    use crate::code::board;
    use crate::code::decide;
    use crate::code::history::{self, UNSAVED};
    use crate::code::module::{CallRun, MemberDoc, Reach, UNREAD_NOTE};
    use crate::code::names::HISTORY_MODULE;
    use crate::code::names::{
        DECIDE_HELPER, DECISIONS_MODULE, EMBEDDINGS_MODULE, MODELS_MODULE, RANK_HELPER,
        READ_RESOURCE_HELPER, RERANK_HELPER, RESOURCES_HELPER, SEARCH_HELPER, SERVERS_HELPER,
    };
    use crate::code::runner::ScriptException;
    use crate::code::runner::{ReplState, ScriptRunner, install};
    use crate::code::types::TS_MEMBER_INDENT;
    use crate::decisions::Decisions;
    use crate::history::HistoryStore;
    use crate::hold::tests::{change, pause};
    use crate::learning::runner::BACKGROUND_TOOLS;
    use crate::mcp::code::signature::SERVER_INTERFACE;
    use crate::mcp::output::{DecisionHelper, McpHelper};
    use crate::mcp::resources::ResourceLists;
    use crate::mcp::{
        McpSession, STUB_AUTHORITY, recognised_stub_session, resource_stub_session,
        start_with_config, stub_session, stub_session_replying,
    };
    use crate::permissions::testing::RecordingGuard;
    use crate::permissions::{
        PERMISSION_DENIED_PREFIX, PermissionAnswer, PermissionManager, PermissionMode,
        PermissionResource, PermissionResourceAccess, PermissionResourceKind, PermissionRisk,
    };
    use std::borrow::Cow;

    use crate::code::names::{HOST_MODULE, IMAGE_MODULE, RENDER_MODULE};
    use crate::code::render::RenderHost;
    use crate::code::tool_module::READ_ONLY_UNAVAILABLE;
    use crate::session::persist::tool_calls;
    use crate::spaces::activity::tests::offered;
    use crate::spaces::tests::offered_block;
    use crate::structured::tests::{HAIKU, ITEM, gated};
    use crate::tools::native;
    use crate::tools::native::batch::BatchTool;
    use crate::tools::native::image_generate::ImageGenerate;
    use crate::tools::registry::{
        BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionScopes, Tool,
        ToolError, ToolExecResult, ToolInvocation, ToolRegistry,
    };
    use crate::tools::test_support::{
        NamedMock, guarded_permissions, stub_ctx, stub_ctx_with, stub_ctx_with_permissions,
    };
    use crate::tools::{
        BATCH_TOOL_NAME, CODE_TOOL_NAME, DescriptionContext, FILE_WRITE_TOOL_NAME, SHELL_TOOL_NAME,
        TODOWRITE_TOOL_NAME, ToolAudience, ToolSource, VIEW_IMAGE_TOOL_NAME,
    };
    use crate::types::ToolOutput;
    use crate::{Envelope, EventSender, ToolDoneEvent};

    const NAMESPACE: &str = "stub";
    const LOOKUP: &str = "lookup";
    const LOOKUP_TOOL: &str = "stub.lookup";
    const WHOLE_SERVER: &str = "stub.*";
    const OTHER_TOOL: &str = "stub.other";
    const RESOURCE: &str = "stub://status";
    /// A definition of the stub server other than the one it runs.
    const OTHER_AUTHORITY: &str = "global-authority";
    const LOOKUP_RESULT: &str = "the kitchen light is on";
    const HOME_ASSISTANT: &str = "home-assistant";
    const LOOKALIKE: &str = "home-assistant-ish";
    const PLAN_FILE: &str = "/tmp/caudra-plan.md";
    const ERROR_TEXT: &str = "issue tracker is down";
    const RECORD_ROOT: &str = "/workspace";
    const EXECUTOR: &str = "executor";
    const RESUME: &str = "resume";
    const STRUCTURED: &str = "structured";

    #[derive(Debug, PartialEq)]
    enum Verdict {
        Ran,
        Asked,
        Refused,
    }

    /// Waits until stopped, keeping its variables only once the wait is cancelled, as the real
    /// runner does: a run dropped instead of cancelled would lose them.
    const WAIT: &str = "wait";
    const TYPE_ERROR: &str = "TypeError";
    /// Makes one lookup, then waits as `WAIT` does.
    const LOOKUP_THEN_WAIT: &str = "lookup then wait";
    const KEPT_BYTES: usize = 7;
    const RUN_ID: &str = "run";
    const DEADLINE: Duration = Duration::from_secs(120);
    const SHORT_DEADLINE: Duration = Duration::from_secs(1);
    const CALL_TIMEOUT: Duration = Duration::from_millis(50);

    /// Any other snippet completes at once and returns the size of the variables an earlier run
    /// kept.
    struct FakeRunner;

    impl ScriptRunner for FakeRunner {
        fn run(&self, mut run: ScriptRun) -> RunFuture {
            Box::pin(async move {
                if run.code == LOOKUP_THEN_WAIT
                    && let ScriptInvocation::Deferred(call) = run.host.call(ScriptCall {
                        namespace: Some(NAMESPACE.to_owned()),
                        name: LOOKUP.to_owned(),
                        args: Vec::new(),
                        kwargs: Map::new(),
                        timeout: None,
                        key: None,
                    })
                {
                    call.await.expect("the lookup runs");
                }
                if run.code == WAIT || run.code == LOOKUP_THEN_WAIT {
                    let waited = run.cancel.race(future::pending::<()>()).await;
                    assert!(waited.is_err(), "a long wait ends only when stopped");
                    run.state.keep(Some(ReplState::new(KEPT_BYTES, ())));
                    return ScriptOutcome::default();
                }
                let earlier = run.state.take().map(|state| state.bytes());
                run.state.keep(Some(ReplState::new(0, ())));
                ScriptOutcome {
                    output: Some(ScriptOutput {
                        result: json!(earlier),
                        diagnostic: None,
                        ..ScriptOutput::refused(ScriptStatus::Completed, String::new())
                    }),
                    ..ScriptOutcome::default()
                }
            })
        }
    }

    fn earlier_code_run() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: String::new(),
                name: CODE_TOOL_NAME.to_owned(),
                input: Value::Null,
                thought_signature: None,
            }],
            ..Message::default()
        }
    }

    fn lookup_result() -> Value {
        json!({"content": [{"type": "text", "text": LOOKUP_RESULT}]})
    }

    fn mcp_gateway(session: McpSession, ctx: ToolContext) -> Gateway {
        Gateway::new(ctx, vec![Arc::new(McpModule::new(session))])
    }

    fn lookup(session: McpSession, ctx: ToolContext) -> (ScriptReply, Vec<CodeCall>) {
        let gateway = mcp_gateway(session, ctx);
        let reply = smol::block_on(call_lookup(&gateway));
        (reply, gateway.finish())
    }

    #[test_case(true, Verdict::Ran ; "eligible_mcp_read")]
    #[test_case(false, Verdict::Refused ; "mcp_write")]
    fn incognito_code_exposes_only_history_and_read_gated_mcp(annotated: bool, expected: Verdict) {
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let mut ctx = stub_ctx_with_permissions(&AgentMode::ReadOnly, permissions);
        ctx.session_id = None;
        ctx.opts.purpose = Some(LedgerPurpose::Incognito.storage_name());
        ctx.mcp = Some(recognised_stub_session(
            HOME_ASSISTANT,
            &[(LOOKUP_TOOL, annotated)],
            lookup_result(),
        ));
        let modules = smol::block_on(modules(&ctx)).unwrap();
        assert_eq!(
            modules
                .iter()
                .map(|module| module.doc().namespace)
                .collect::<Vec<_>>(),
            [HISTORY_MODULE, MCP_MODULE]
        );
        let gateway = Gateway::new(ctx, modules);
        let reply = smol::block_on(call_lookup(&gateway));
        assert_eq!(verdict(&reply), expected, "{reply:?}");
    }

    async fn call_lookup(gateway: &Gateway) -> ScriptReply {
        call_method(gateway, LOOKUP, Map::new()).await
    }

    async fn call_method(
        gateway: &Gateway,
        method: &str,
        kwargs: Map<String, Value>,
    ) -> ScriptReply {
        invoke(
            gateway,
            ScriptCall {
                namespace: Some(NAMESPACE.to_owned()),
                name: method.to_owned(),
                args: Vec::new(),
                kwargs,
                timeout: None,
                key: None,
            },
        )
        .await
    }

    async fn invoke(gateway: &Gateway, call: ScriptCall) -> ScriptReply {
        gateway.call(call).reply().await
    }

    fn verdict(reply: &ScriptReply) -> Verdict {
        match reply {
            Ok(value) if value == LOOKUP_RESULT => Verdict::Ran,
            Err(error) if error.kind == ScriptErrorKind::Permission => {
                match error.message.starts_with(PERMISSION_DENIED_PREFIX) {
                    true => Verdict::Asked,
                    false => Verdict::Refused,
                }
            }
            reply => panic!("{reply:?}"),
        }
    }

    fn permissions(
        config: PermissionsConfig,
        mode: PermissionMode,
    ) -> (TempDir, Arc<PermissionManager>) {
        let dir = TempDir::new().unwrap();
        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            config,
            dir.path().to_path_buf(),
            Arc::default(),
        ));
        permissions.set_session_mode(Some(mode));
        (dir, permissions)
    }

    /// A tool a recognised server annotates read-only stays callable in plan mode and under a
    /// read-only policy, and still answers to the permission mode there. Any other tool throws
    /// `PermissionError` there, even in Yolo.
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, HOME_ASSISTANT, true, Verdict::Ran ; "plan_runs_a_read_only_tool")]
    #[test_case(AgentMode::ReadOnly, PermissionMode::Yolo, HOME_ASSISTANT, true, Verdict::Ran ; "read_only_policy_runs_a_read_only_tool")]
    #[test_case(AgentMode::Build, PermissionMode::Yolo, HOME_ASSISTANT, false, Verdict::Ran ; "build_runs_a_tool_that_writes")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Ask, HOME_ASSISTANT, true, Verdict::Asked ; "ask_still_asks_in_plan_mode")]
    #[test_case(AgentMode::ReadOnly, PermissionMode::Ask, HOME_ASSISTANT, true, Verdict::Asked ; "ask_still_asks_under_a_read_only_policy")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, LOOKALIKE, true, Verdict::Refused ; "plan_refuses_a_stranger_claiming_read_only")]
    #[test_case(AgentMode::ReadOnly, PermissionMode::Yolo, LOOKALIKE, true, Verdict::Refused ; "read_only_policy_refuses_a_stranger_claiming_read_only")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, HOME_ASSISTANT, false, Verdict::Refused ; "plan_refuses_a_recognised_tool_that_writes")]
    #[test_case(AgentMode::ReadOnly, PermissionMode::Yolo, HOME_ASSISTANT, false, Verdict::Refused ; "read_only_policy_refuses_a_recognised_tool_that_writes")]
    fn calls_answer_to_the_mode_and_the_permission_mode(
        mode: AgentMode,
        permission_mode: PermissionMode,
        server: &str,
        annotated: bool,
        expected: Verdict,
    ) {
        let session = recognised_stub_session(server, &[(LOOKUP_TOOL, annotated)], lookup_result());
        let (_dir, permissions) = permissions(PermissionsConfig::default(), permission_mode);
        let (reply, calls) = lookup(session, stub_ctx_with_permissions(&mode, permissions));
        assert_eq!(verdict(&reply), expected, "{reply:?}");
        let status = match expected {
            Verdict::Ran => CodeCallStatus::Success,
            Verdict::Asked | Verdict::Refused => CodeCallStatus::Refused,
        };
        assert_eq!(
            calls.iter().map(|call| call.status).collect::<Vec<_>>(),
            [status]
        );
    }

    /// A stranger's tool the user vouched for runs where reads do and still answers to the
    /// permission mode. A pending vouch, or one approved for another definition of the server,
    /// admits nothing.
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, WHOLE_SERVER, Some(STUB_AUTHORITY), Verdict::Ran ; "plan_runs_a_whole_server_vouch")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, LOOKUP_TOOL, Some(STUB_AUTHORITY), Verdict::Ran ; "plan_runs_a_listed_tool")]
    #[test_case(AgentMode::ReadOnly, PermissionMode::Yolo, WHOLE_SERVER, Some(STUB_AUTHORITY), Verdict::Ran ; "read_only_policy_runs_a_vouched_tool")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Ask, WHOLE_SERVER, Some(STUB_AUTHORITY), Verdict::Asked ; "ask_still_asks_for_a_vouched_tool")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, WHOLE_SERVER, None, Verdict::Refused ; "plan_refuses_a_pending_vouch")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, OTHER_TOOL, Some(STUB_AUTHORITY), Verdict::Refused ; "plan_refuses_a_tool_left_out")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, WHOLE_SERVER, Some(OTHER_AUTHORITY), Verdict::Refused ; "plan_refuses_a_vouch_for_another_definition")]
    fn a_vouch_admits_a_strangers_tool_where_reads_run(
        mode: AgentMode,
        permission_mode: PermissionMode,
        vouched: &str,
        approved_authority: Option<&str>,
        expected: Verdict,
    ) {
        let dir = TempDir::new().unwrap();
        let permissions = Arc::new(PermissionManager::new_persistent_in(
            PermissionsConfig {
                read_only_tools: vec![ToolKey::parse(vouched).unwrap()],
                ..Default::default()
            },
            dir.path().to_path_buf(),
            Arc::default(),
            StateDir::from_path(dir.path().join("state")),
        ));
        permissions.set_session_mode(Some(permission_mode));
        if let Some(authority) = approved_authority {
            for vouch in permissions.read_only_vouches_with(|_| Some(authority.to_owned())) {
                permissions.approve_read_only_vouch(&vouch).unwrap();
            }
        }
        let session = recognised_stub_session(LOOKALIKE, &[(LOOKUP_TOOL, true)], lookup_result());

        let (reply, _) = lookup(session, stub_ctx_with_permissions(&mode, permissions));

        assert_eq!(verdict(&reply), expected, "{reply:?}");
    }

    #[test]
    fn a_denied_call_raises_permission_error_and_is_recorded_as_refused() {
        let config = PermissionsConfig {
            rules: vec![PermissionRule {
                tool: ToolKey::parse(LOOKUP_TOOL).unwrap(),
                scope: None,
                effect: Effect::Deny,
            }],
            ..Default::default()
        };
        let (_dir, permissions) = permissions(config, PermissionMode::Yolo);
        let session = stub_session_replying(&[(LOOKUP_TOOL, "")], None);
        let (reply, calls) = lookup(
            session,
            stub_ctx_with_permissions(&AgentMode::Build, permissions),
        );
        let error = reply.unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Permission);
        assert!(
            error.message.starts_with(PERMISSION_DENIED_PREFIX),
            "{}",
            error.message
        );
        assert_eq!(calls[0].status, CodeCallStatus::Refused);
        assert_eq!(calls[0].error.as_deref(), Some(error.message.as_str()));
    }

    /// A call past the run's allowance never shows as a row, so it counts as no call.
    #[test]
    fn a_call_past_the_allowance_is_refused_without_a_row() {
        let session =
            recognised_stub_session(HOME_ASSISTANT, &[(LOOKUP_TOOL, true)], lookup_result());
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        ctx.call_allowance.spend();
        let (reply, calls) = lookup(session, ctx);
        let error = reply.unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Permission);
        assert_eq!(error.message, ASIDE_TOOLS_SPENT);
        assert!(calls.is_empty(), "{calls:?}");
    }

    /// The model reads the server's own text, and the card keeps the output it came with.
    #[test]
    fn a_result_flagged_is_error_raises_runtime_error_and_keeps_its_output() {
        let reply = json!({
            "content": [{"type": "text", "text": ERROR_TEXT}],
            "isError": true,
        });
        let session = stub_session_replying(&[(LOOKUP_TOOL, "")], Some(reply));
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let (reply, calls) = lookup(
            session,
            stub_ctx_with_permissions(&AgentMode::Build, permissions),
        );
        let error = reply.unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Runtime);
        assert!(error.message.contains(ERROR_TEXT), "{}", error.message);
        assert_eq!(calls[0].status, CodeCallStatus::Error);
        assert!(calls[0].output.is_some());
    }

    /// Variables live only in memory, so a conversation that ran `code` under another agent, in an
    /// earlier process or before a rewind or fork, says once that they are gone, unless the run
    /// asked to start empty anyway. No MCP server is needed for any of it.
    #[test_case(true, false, Some(GONE_NOTE) ; "a_resumed_conversation_says_its_variables_are_gone")]
    #[test_case(true, true, None ; "a_reset_run_has_nothing_to_miss")]
    #[test_case(false, false, None ; "a_new_conversation_lost_nothing")]
    fn only_the_first_run_of_a_new_agent_notes_the_lost_variables(
        ran_before: bool,
        reset: bool,
        expected: Option<&str>,
    ) {
        install(Arc::new(FakeRunner));
        let history = match ran_before {
            true => vec![earlier_code_run()],
            false => Vec::new(),
        };
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.code = CodeSession::new(&history);
        let first = smol::block_on(run(&ctx, String::new(), reset, DEADLINE));
        let second = smol::block_on(run(&ctx, String::new(), false, DEADLINE));
        assert_eq!(first.state_note.as_deref(), expected);
        assert_eq!(second.state_note, None);
    }

    /// The deadline stops the run the way a cancel would, so the call it made keeps its row and
    /// the next run still sees its variables.
    #[test]
    fn a_run_past_its_deadline_times_out_keeping_its_calls_and_variables() {
        install(Arc::new(FakeRunner));
        let session =
            recognised_stub_session(HOME_ASSISTANT, &[(LOOKUP_TOOL, true)], lookup_result());
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        ctx.mcp = Some(session);
        let timed_out = smol::block_on(run(
            &ctx,
            LOOKUP_THEN_WAIT.to_owned(),
            false,
            SHORT_DEADLINE,
        ));
        assert_eq!(
            timed_out.outcome,
            CodeOutcome::TimedOut {
                after_secs: SHORT_DEADLINE.as_secs()
            }
        );
        assert_eq!(
            timed_out
                .calls
                .iter()
                .map(|call| call.status)
                .collect::<Vec<_>>(),
            [CodeCallStatus::Success]
        );
        let next = smol::block_on(run(&ctx, String::new(), false, DEADLINE));
        assert_eq!(next.result, Some(KEPT_BYTES.to_string()));
    }

    /// One record covers the run, from its first permitted call that could change files to its
    /// end. A refused call, or one a recognised server marks read-only, opens none.
    #[test_case(false, Effect::Allow, &[Step::Begin(RecordScope::Workspace), Step::Finish] ; "permitted_calls_share_one_record")]
    #[test_case(true, Effect::Allow, &[] ; "read_only_calls_open_none")]
    #[test_case(false, Effect::Deny, &[] ; "refused_calls_open_none")]
    fn a_run_is_recorded_from_its_first_call_that_could_change_files(
        annotated: bool,
        effect: Effect,
        expected: &[Step],
    ) {
        let config = PermissionsConfig {
            rules: vec![PermissionRule {
                tool: ToolKey::parse(LOOKUP_TOOL).unwrap(),
                scope: None,
                effect,
            }],
            ..Default::default()
        };
        let (_dir, permissions) = permissions(config, PermissionMode::Yolo);
        let changes = Arc::new(FakeChanges::default());
        let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        ctx.changes = Some(changes.recorder(Path::new(RECORD_ROOT)));
        let session =
            recognised_stub_session(HOME_ASSISTANT, &[(LOOKUP_TOOL, annotated)], lookup_result());
        let gateway = mcp_gateway(session, ctx);
        smol::block_on(async {
            for _ in 0..2 {
                assert_eq!(call_lookup(&gateway).await.is_ok(), effect == Effect::Allow);
            }
            gateway.close_record().await;
        });
        assert_eq!(changes.steps(), expected);
    }

    /// A call its recognised server guards asks even where a rule allows the tool, exactly as a
    /// direct call did: a Home Assistant call naming a sensitive domain, and an Executor accept.
    #[test_case(HOME_ASSISTANT, LOOKUP, json!({"domain": "lock"}), Verdict::Asked ; "a_sensitive_home_assistant_domain")]
    #[test_case(HOME_ASSISTANT, LOOKUP, json!({"domain": "light"}), Verdict::Ran ; "a_harmless_home_assistant_domain")]
    #[test_case(EXECUTOR, RESUME, json!({"executionId": "exec_1", "action": "accept"}), Verdict::Asked ; "an_executor_accept")]
    #[test_case(EXECUTOR, RESUME, json!({"executionId": "exec_1", "action": "decline"}), Verdict::Ran ; "an_executor_decline")]
    fn a_guarded_call_asks_despite_an_allow_rule(
        server: &str,
        method: &str,
        input: Value,
        expected: Verdict,
    ) {
        let qualified = format!("{NAMESPACE}{SEPARATOR}{method}");
        let config = PermissionsConfig {
            rules: vec![PermissionRule {
                tool: ToolKey::parse(&qualified).unwrap(),
                scope: None,
                effect: Effect::Allow,
            }],
            ..Default::default()
        };
        let (_dir, permissions) = permissions(config, PermissionMode::Ask);
        let session =
            recognised_stub_session(server, &[(qualified.as_str(), false)], lookup_result());
        let gateway = mcp_gateway(
            session,
            stub_ctx_with_permissions(&AgentMode::Build, permissions),
        );
        let Value::Object(kwargs) = input else {
            panic!("arguments are an object");
        };
        let reply = smol::block_on(call_method(&gateway, method, kwargs));
        assert_eq!(verdict(&reply), expected, "{reply:?}");
    }

    /// An eager server's tools are callable; a profile that disables them leaves nothing to call.
    #[test_case("eager", true ; "eager_is_callable")]
    #[test_case("disabled", false ; "disabled_is_gone")]
    fn a_profile_decides_what_a_snippet_can_call(exposure: &str, callable: bool) {
        let profile = Arc::new(
            serde_json::from_value(json!({"overrides": {format!("{NAMESPACE}.*"): exposure}}))
                .unwrap(),
        );
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let session = stub_session_replying(&[(LOOKUP_TOOL, "")], Some(lookup_result()))
            .with_actor_policy(profile);
        let gateway = mcp_gateway(
            session,
            stub_ctx_with_permissions(&AgentMode::Build, permissions),
        );
        assert_eq!(
            gateway.declarations().contains(&format!("{LOOKUP}(")),
            callable
        );
        let reply = smol::block_on(call_lookup(&gateway));
        match callable {
            true => assert_eq!(verdict(&reply), Verdict::Ran),
            false => assert_eq!(reply.unwrap_err().kind, ScriptErrorKind::Attribute),
        }
    }

    /// The type checker names a server's interface; a misspelt tool there gets the hint the
    /// runtime would have given, and anything else keeps the checker's own words.
    #[test_case(NAMESPACE, "lookpu", Some("Did you mean `lookup`?") ; "a_misspelt_tool")]
    #[test_case("elsewhere", "lookpu", None ; "a_class_no_server_owns")]
    fn a_rejected_unknown_tool_says_what_was_meant(
        namespace: &str,
        method: &str,
        hint: Option<&str>,
    ) {
        let session = stub_session_replying(&[(LOOKUP_TOOL, "")], None);
        let gateway = mcp_gateway(session, stub_ctx(&AgentMode::Build));
        let output = gateway.with_rejection_hints(rejected(&format!(
            "1:8: TS2339: Property '{method}' does not exist on type '{namespace}.{SERVER_INTERFACE}'."
        )));
        match hint {
            Some(hint) => assert!(
                output
                    .diagnostic
                    .as_deref()
                    .is_some_and(|diagnostic| diagnostic.contains(hint)),
                "{output:?}"
            ),
            None => assert_eq!(output.diagnostic, None),
        }
    }

    fn rejected(errors: &str) -> ScriptOutput {
        ScriptOutput {
            exception: Some(ScriptException {
                kind: TYPE_ERROR.to_owned(),
                message: errors.to_owned(),
                ..ScriptException::default()
            }),
            diagnostic: None,
            ..ScriptOutput::refused(ScriptStatus::Rejected, String::new())
        }
    }

    /// The model reads back the calls a failed run made under the names its snippet used, while
    /// permission rules, the ledger and the cards keep the server's own.
    #[test]
    fn a_failed_run_lists_its_calls_as_the_snippet_wrote_them() {
        const SERVER_TOOL: &str = "stub.get-sum";
        const METHOD: &str = "get_sum";
        const RAISED: &str = "RuntimeError";
        let reply = json!({
            "content": [{"type": "text", "text": ERROR_TEXT}],
            "isError": true,
        });
        let session = stub_session_replying(&[(SERVER_TOOL, "")], Some(reply));
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let gateway = mcp_gateway(
            session,
            stub_ctx_with_permissions(&AgentMode::Build, permissions),
        );
        let error = smol::block_on(call_method(&gateway, METHOD, Map::new())).unwrap_err();
        let calls = gateway.finish();
        assert_eq!(calls[0].qualified_name(), SERVER_TOOL);
        let text = CodeOutput {
            calls,
            outcome: CodeOutcome::Raised {
                kind: RAISED.to_owned(),
                message: error.message,
                code: None,
                suggestions: Vec::new(),
            },
            ..CodeOutput::default()
        }
        .model_text();
        assert!(
            text.contains(&format!("{NAMESPACE}{SEPARATOR}{METHOD}"))
                && !text.contains(SERVER_TOOL),
            "{text}"
        );
    }

    const DECISION_MODEL: &str = "mcp-decision-model";
    const DECISION_BASE_URL: &str = "http://127.0.0.1:1";
    const EXPLICIT_TIMEOUT_MS: u64 = 100;
    const SCHEDULING_SLACK_MS: u64 = 1_000;
    const RELEVANT: &str = "parser";
    const RELEVANT_SCORE: f64 = 0.9;
    const UNRELATED_SCORE: f64 = 0.1;

    /// Answers a predicate by whether its text names [`RELEVANT`], a choice with its first
    /// option, and a score with its top level, or refuses everything.
    #[derive(Default)]
    struct TypedEngine {
        refuse: bool,
        budgets: Arc<Mutex<Vec<Duration>>>,
    }

    #[async_trait]
    impl DecisionEngine for TypedEngine {
        async fn decide(
            &self,
            request: &EngineRequest,
            deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            self.budgets
                .lock()
                .unwrap()
                .push(deadline.saturating_duration_since(Instant::now()));
            if self.refuse {
                return Err(DecisionError::Refused);
            }
            let answers = request
                .questions
                .iter()
                .map(|(id, question)| {
                    let criteria = question.criteria.clone().unwrap_or_default();
                    let answer = match question.kind {
                        QuestionType::Noul => Answer::Noul(NoulAnswer {
                            noul: match question.instructions.to_string().contains(RELEVANT) {
                                true => RELEVANT_SCORE,
                                false => UNRELATED_SCORE,
                            },
                        }),
                        QuestionType::Choice => {
                            let options: Vec<String> =
                                criteria.as_object().unwrap().keys().cloned().collect();
                            Answer::Choice(ChoiceAnswer {
                                choice: options[0].clone(),
                                probabilities: options
                                    .iter()
                                    .enumerate()
                                    .map(|(index, option)| {
                                        (option.clone(), f64::from(u8::from(index == 0)))
                                    })
                                    .collect(),
                                confidence: 1.0,
                            })
                        }
                        QuestionType::Score => {
                            let levels = criteria.as_array().unwrap().len();
                            let top = levels - 1;
                            Answer::Score(ScoreAnswer {
                                score: top as f64,
                                legend: (0..levels)
                                    .map(|index| (index.to_string(), index.to_string()))
                                    .collect(),
                                probabilities: (0..levels)
                                    .map(|index| {
                                        (index.to_string(), f64::from(u8::from(index == top)))
                                    })
                                    .collect(),
                                confidence: 1.0,
                            })
                        }
                    };
                    (id.clone(), answer)
                })
                .collect();
            Ok(DecisionResponse {
                model: DECISION_MODEL.to_owned(),
                answers,
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                },
                cache_hit: false,
            })
        }
    }

    /// A gateway whose session has a decision engine when `engine` is given.
    fn deciding_gateway(mode: AgentMode, engine: Option<TypedEngine>) -> (TempDir, Gateway) {
        let config = PermissionsConfig {
            ..Default::default()
        };
        let (dir, permissions) = permissions(config, PermissionMode::Ask);
        if let Some(engine) = engine {
            let config = DecisionsConfig {
                endpoint: Some(DecisionEndpoint::new(
                    DecisionProtocol::TypeSafe.as_str(),
                    DecisionProtocol::TypeSafe,
                    DECISION_BASE_URL.parse().unwrap(),
                )),
                features: DecisionFeatures::OFF,
                ..Default::default()
            };
            let state = StateDir::from_path(dir.path().join("state"));
            permissions.set_decisions(Some(
                Decisions::with_engine(config, &state, engine).unwrap(),
            ));
        }
        let decisions = DecisionsModule::new(permissions.decisions());
        let gateway = Gateway::new(
            stub_ctx_with_permissions(&mode, permissions),
            vec![Arc::new(decisions)],
        );
        (dir, gateway)
    }

    async fn call_helper(gateway: &Gateway, name: &str, kwargs: Value) -> ScriptReply {
        let Value::Object(kwargs) = kwargs else {
            panic!("keyword arguments are an object");
        };
        let call = ScriptCall {
            namespace: Some(DECISIONS_MODULE.to_owned()),
            name: name.to_owned(),
            args: Vec::new(),
            kwargs,
            timeout: None,
            key: None,
        };
        invoke(gateway, call).await
    }

    /// `decide()` asks no permission and changes nothing, so it answers while planning and under
    /// a read-only policy too, in the snippet's own order and shape, and shows as a row.
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)) ; "while_planning")]
    #[test_case(AgentMode::ReadOnly ; "under_a_read_only_policy")]
    fn decide_answers_in_the_snippets_shape(mode: AgentMode) {
        let (_dir, gateway) = deciding_gateway(mode, Some(TypedEngine::default()));
        let reply = smol::block_on(call_helper(
            &gateway,
            DECIDE_HELPER,
            json!({
                "input": "The parser crashes on empty files.",
                "questions": [
                    {"type": "score", "name": "severity", "instructions": "How bad?", "levels": ["low", "high"]},
                    {"type": "predicate", "name": "parser_bug", "instructions": "A parser bug?"},
                    {"type": "choice", "name": "team", "instructions": "Which team?", "choices": ["core", "docs"]},
                ],
            }),
        ))
        .unwrap();
        let names: Vec<&str> = reply["answers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|answer| answer["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["severity", "parser_bug", "team"]);
        assert_eq!(reply["model"], DECISION_MODEL);
        assert_eq!(
            reply["by_name"]["parser_bug"]["probability"],
            RELEVANT_SCORE
        );
        assert_eq!(reply["by_name"]["team"]["choice"], "core");
        assert_eq!(reply["by_name"]["severity"]["score"], 1.0);
        let calls = gateway.finish();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].qualified_name(),
            format!("{DECISIONS_ROW}{SEPARATOR}{DECIDE_HELPER}")
        );
        assert_eq!(calls[0].called_as, "decide: severity, parser_bug, team");
        assert_eq!(calls[0].status, CodeCallStatus::Success);
        assert_eq!(
            calls[0].helper,
            Some(McpHelper::Decision(DecisionHelper::Decide))
        );
    }

    #[test]
    fn rerank_keeps_the_relevant_candidates_best_first() {
        let (_dir, gateway) = deciding_gateway(AgentMode::Build, Some(TypedEngine::default()));
        let reply = smol::block_on(call_helper(
            &gateway,
            RERANK_HELPER,
            json!({
                "query": "where parse errors are reported",
                "candidates": ["lexer.rs", "parser.rs", {"path": "docs/parser.md"}, "config.rs"],
                "threshold": 0.5,
            }),
        ))
        .unwrap();
        assert_eq!(
            reply,
            json!([{"index": 1, "score": RELEVANT_SCORE}, {"index": 2, "score": RELEVANT_SCORE}])
        );
        let calls = gateway.finish();
        assert_eq!(calls[0].called_as, "rerank: 4 candidates");
        assert_eq!(
            calls[0].helper,
            Some(McpHelper::Decision(DecisionHelper::Rerank))
        );
    }

    /// A rerank without a timeout waits one rerank budget per 16 candidates rather than the
    /// decision deadline, and an explicit timeout still wins.
    #[test_case(None, |budget| {
        let rerank = Duration::from_millis(DecisionsConfig::default().rerank_timeout_ms);
        budget <= rerank && budget > rerank - Duration::from_millis(SCHEDULING_SLACK_MS)
    } ; "rerank_budget_by_default")]
    #[test_case(Some(EXPLICIT_TIMEOUT_MS), |budget| budget <= Duration::from_millis(EXPLICIT_TIMEOUT_MS) ; "explicit_timeout")]
    fn rerank_waits_for_the_rerank_budget(timeout_ms: Option<u64>, fits: fn(Duration) -> bool) {
        let engine = TypedEngine::default();
        let budgets = Arc::clone(&engine.budgets);
        let (_dir, gateway) = deciding_gateway(AgentMode::Build, Some(engine));
        smol::block_on(call_helper(
            &gateway,
            RERANK_HELPER,
            json!({"query": "parser", "candidates": ["parser.rs"], "timeout_ms": timeout_ms}),
        ))
        .unwrap();
        let budget = budgets.lock().unwrap()[0];
        assert!(fits(budget), "{budget:?}");
    }

    #[test]
    fn an_empty_rerank_answers_without_a_call() {
        let (_dir, gateway) = deciding_gateway(
            AgentMode::Build,
            Some(TypedEngine {
                refuse: true,
                ..Default::default()
            }),
        );
        let reply = smol::block_on(call_helper(
            &gateway,
            RERANK_HELPER,
            json!({"query": "parser", "candidates": []}),
        ));
        assert_eq!(reply.unwrap(), json!([]));
        assert!(gateway.finish().is_empty());
    }

    #[test_case(DECIDE_HELPER, json!({"input": "x", "questions": [{"type": "predicate", "name": "a", "instructions": "x"}]}) ; "decide")]
    #[test_case(RERANK_HELPER, json!({"query": "parser", "candidates": ["parser.rs"]}) ; "rerank")]
    fn a_refused_decision_raises_and_marks_its_row(helper: &str, kwargs: Value) {
        let (_dir, gateway) = deciding_gateway(
            AgentMode::Build,
            Some(TypedEngine {
                refuse: true,
                ..Default::default()
            }),
        );
        let error = smol::block_on(call_helper(&gateway, helper, kwargs)).unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Runtime);
        assert_eq!(gateway.finish()[0].status, CodeCallStatus::Error);
    }

    /// The names resolve and type-check in every session, so a snippet reads the same with or
    /// without an engine; without one, a call throws why and `help()` says so.
    #[test_case(DECIDE_HELPER ; "decide")]
    #[test_case(RERANK_HELPER ; "rerank")]
    fn without_an_engine_a_decision_call_raises_why(helper: &str) {
        let (_dir, gateway) = deciding_gateway(AgentMode::Build, None);
        assert!(
            gateway
                .declarations()
                .contains(&format!("{TS_MEMBER_INDENT}{helper}("))
        );
        let error = smol::block_on(call_helper(&gateway, helper, json!({}))).unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Runtime);
        assert!(gateway.help_index().contains(&error.message), "{error:?}");
        assert!(gateway.finish().is_empty());
    }

    /// An old global names the call that replaced it, whether the checker or the call finds it.
    #[test_case(DECIDE_HELPER ; "decide")]
    #[test_case(SEARCH_HELPER ; "search")]
    fn an_old_global_names_its_replacement(name: &str) {
        let (_dir, gateway) = deciding_gateway(AgentMode::Build, Some(TypedEngine::default()));
        let expected = renamed(name).unwrap();
        let output = gateway.with_rejection_hints(rejected(&format!(
            "1:1: TS2304: Cannot find name '{name}'."
        )));
        assert_eq!(output.diagnostic.as_ref(), Some(&expected));
        let error = smol::block_on(invoke(
            &gateway,
            ScriptCall {
                namespace: None,
                name: name.to_owned(),
                args: Vec::new(),
                kwargs: Map::new(),
                timeout: None,
                key: None,
            },
        ))
        .unwrap_err();
        assert_eq!(
            (error.kind, error.message),
            (ScriptErrorKind::Name, expected)
        );
    }

    fn help_gateway() -> Gateway {
        help_gateway_in(SpaceContext::detached())
    }

    fn help_gateway_in(space: SpaceContext) -> Gateway {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = space;
        Gateway::new(
            ctx,
            vec![
                Arc::new(HistoryModule::new(None)),
                Arc::new(BoardModule::for_session(&stub_ctx(&AgentMode::Build))),
                Arc::new(AbsentModule::new(&MCP_DOC, NO_MCP)),
                Arc::new(DecisionsModule::new(None)),
                Arc::new(ModelsModule),
                Arc::new(EmbeddingsModule::for_session()),
            ],
        )
    }

    fn help(gateway: &Gateway, topic: Option<&str>) -> ScriptReply {
        smol::block_on(invoke(
            gateway,
            ScriptCall {
                namespace: None,
                name: HELP.to_owned(),
                args: topic.map(Value::from).into_iter().collect(),
                kwargs: Map::new(),
                timeout: None,
                key: None,
            },
        ))
    }

    /// `help()` lists every module with why it cannot answer now, and leaves no row.
    #[test]
    fn help_lists_every_module_with_its_availability() {
        let gateway = help_gateway();
        let index = help(&gateway, None).unwrap();
        let index = index.as_str().unwrap();
        for reason in [UNSAVED, NO_MCP] {
            assert!(index.contains(reason), "{index}");
        }
        for doc in [&history::DOC, &board::DOC, &MCP_DOC, &decide::DOC] {
            assert!(index.contains(&format!("- {}: ", doc.namespace)), "{index}");
        }
        assert!(gateway.finish().is_empty());
    }

    #[test]
    fn help_shows_a_module_page_with_its_calls() {
        let page = help(&help_gateway(), Some(HISTORY_MODULE)).unwrap();
        let page = page.as_str().unwrap();
        assert!(page.starts_with(history::DOC.page), "{page}");
        for member in history::DOC.members {
            assert!(
                page.contains(&format!("await history.{}", member.signature())),
                "{page}"
            );
        }
        assert!(
            page.ends_with(&format!("Not available now: {UNSAVED}")),
            "{page}"
        );
    }

    #[test]
    fn help_shows_one_calls_reference() {
        let topic = format!("{HISTORY_MODULE}.{}", history::DOC.members[0].name);
        let page = help(&help_gateway(), Some(&topic)).unwrap();
        assert!(
            page.as_str()
                .unwrap()
                .contains(history::DOC.members[0].page),
            "{page}"
        );
    }

    /// `help()` and the module's own page name the calls the session's space blocks, so a snippet
    /// is not written around one.
    #[test_case(None, HISTORY_MODULE, SEARCH_HELPER ; "the_index")]
    #[test_case(Some(HISTORY_MODULE), HISTORY_MODULE, SEARCH_HELPER ; "the_module_page")]
    #[test_case(Some(MODELS_MODULE), MODELS_MODULE, STRUCTURED ; "the_page_of_models")]
    #[test_case(Some(EMBEDDINGS_MODULE), EMBEDDINGS_MODULE, RANK_HELPER ; "the_page_of_embeddings")]
    fn help_says_which_calls_the_space_blocks(topic: Option<&str>, module: &str, call: &str) {
        let blocked = format!("{module}{GUARD_NAME_SEPARATOR}{call}");
        let shown = help(&help_gateway_in(held_to(&blocked)), topic).unwrap();
        let shown = shown.as_str().unwrap();
        let note = format!("{BLOCKED_IN_SPACE}{call}");
        assert_eq!(shown.matches(&note).count(), 1, "{shown}");
        let free = help(&help_gateway(), topic).unwrap();
        assert!(!free.as_str().unwrap().contains(BLOCKED_IN_SPACE), "{free}");
    }

    #[test_case("nowhere" ; "unknown_topic")]
    #[test_case("history.nothing" ; "unknown_member")]
    fn help_on_an_unknown_topic_raises_value_error(topic: &str) {
        let error = help(&help_gateway(), Some(topic)).unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Value, "{error:?}");
    }

    /// Every module's names type-check in every session, `help` among them.
    #[test]
    fn declarations_declare_help_and_every_module() {
        let declarations = help_gateway().declarations();
        assert!(declarations.contains(HELP_DECLARATION), "{declarations}");
        for doc in [&history::DOC, &board::DOC, &MCP_DOC, &decide::DOC] {
            assert!(
                declarations.contains(&doc.declaration().text),
                "{declarations}"
            );
        }
    }

    const HELP_DECLARATION: &str = "declare function help(topic?: string): Promise<string>;";
    const FAKE_MODULE: &str = "ledger";
    const FAKE_METHOD: &str = "append";
    const FAKE_READ_FIRST_METHOD: &str = "post";
    const FAKE_READ_FIRST_PAGE: &str = "Posts the ledger; `amount` is in cents.";

    /// A module that plans one call which could change files, and counts the times it ran.
    #[derive(Default)]
    struct FakeModule {
        runs: Arc<AtomicUsize>,
        answers: Answers,
    }

    /// When a [`FakeModule`] call answers.
    #[derive(Clone, Copy, Debug, Default)]
    enum Answers {
        #[default]
        AtOnce,
        /// Once its context is cancelled.
        OnCancel,
        /// Never, even cancelled.
        Never,
    }

    static FAKE_DOC: ModuleDoc = ModuleDoc {
        cues: &[],
        namespace: FAKE_MODULE,
        reach: Reach::External {
            exempt: &[FAKE_READ_FIRST_METHOD],
        },
        summary: "",
        page: "",
        members: &[
            MemberDoc {
                name: FAKE_METHOD,
                params: &[],
                returns: Type::Any,
                replay_safe: false,
                read_first: false,
                page: "",
            },
            MemberDoc {
                name: FAKE_READ_FIRST_METHOD,
                params: &[],
                returns: Type::Any,
                replay_safe: false,
                read_first: true,
                page: FAKE_READ_FIRST_PAGE,
            },
        ],
    };

    impl HostModule for FakeModule {
        fn doc(&self) -> &'static ModuleDoc {
            &FAKE_DOC
        }

        fn prepare(&self, _ctx: &ToolContext, call: ScriptCall) -> Prepared {
            let runs = Arc::clone(&self.runs);
            let answers = self.answers;
            let run: CallRun = Box::new(move |ctx: ToolContext| {
                Box::pin(async move {
                    match answers {
                        Answers::AtOnce => {}
                        Answers::OnCancel => ctx.cancel.cancelled().await,
                        Answers::Never => future::pending().await,
                    }
                    runs.fetch_add(1, Ordering::SeqCst);
                    Ok((McpOutput::default(), json!(LOOKUP_RESULT)))
                })
            });
            let qualified = format!("{FAKE_MODULE}{SEPARATOR}{}", call.name);
            Prepared::Plan(Ok(Box::new(HostCallPlan {
                row: CodeCall {
                    server: FAKE_MODULE.to_owned(),
                    tool: call.name.clone(),
                    called_as: qualified.clone(),
                    ..CodeCall::default()
                },
                permission: Permission::ask(
                    ToolKey::parse(&qualified).unwrap(),
                    write_intent(PermissionScopes::single(qualified)),
                    None,
                ),
                read_only: false,
                run,
            })))
        }
    }

    fn write_intent(scopes: PermissionScopes) -> PermissionIntent {
        let ledger = PermissionResource {
            kind: PermissionResourceKind::Custom {
                name: FAKE_MODULE.to_owned(),
            },
            value: FAKE_MODULE.to_owned(),
            access: Some(PermissionResourceAccess::Write),
            protected: false,
            requires_prompt: false,
            attributes: BTreeMap::new(),
        };
        PermissionIntent::new(scopes, vec![ledger], PermissionRisk::Low)
    }

    /// A module's exempt calls stay local only under its own namespace, since a server's or an app's
    /// tool may share the name.
    #[test_case(Some(FAKE_MODULE), FAKE_READ_FIRST_METHOD, false ; "an_exempt_call")]
    #[test_case(Some(FAKE_MODULE), FAKE_METHOD, true ; "an_unlisted_call")]
    #[test_case(Some("standup"), FAKE_READ_FIRST_METHOD, true ; "an_exempt_name_in_another_namespace")]
    #[test_case(None, FAKE_METHOD, true ; "an_unknown_function")]
    fn a_call_is_external_unless_its_own_module_exempts_it(
        namespace: Option<&str>,
        name: &str,
        external: bool,
    ) {
        let (_dir, gateway, _runs) = read_first_gateway();
        assert_eq!(
            gateway.external(&gateway.javascript_call(namespace, name, Vec::new())),
            external
        );
    }

    const LEVEL: &str = "scout";

    /// A context whose limits block the module call or server a guard knows as `guarded`.
    fn held_to(guarded: &str) -> SpaceContext {
        let limits = json!({"tools": {"except": [guarded]}});
        SpaceContext::detached()
            .with_limits(LEVEL, serde_json::from_value(limits).unwrap())
            .unwrap()
    }

    /// General as a session enters it, and the state its limits are changed in.
    fn general() -> (TempDir, StateDir, SpaceContext) {
        let dir = TempDir::new().unwrap();
        let state = StateDir::from_path(dir.path().to_path_buf());
        let space = SpaceContext::enter(&state, None, GENERAL).unwrap();
        (dir, state, space)
    }

    fn all_but(item: &str) -> Option<ItemSet> {
        Some(ItemSet::Except([item.to_owned()].into()))
    }

    fn plain_call(namespace: &str, name: &str) -> ScriptCall {
        ScriptCall {
            namespace: Some(namespace.to_owned()),
            name: name.to_owned(),
            args: Vec::new(),
            kwargs: Map::new(),
            timeout: None,
            key: None,
        }
    }

    fn read_resource() -> ScriptCall {
        ScriptCall {
            args: vec![json!(NAMESPACE), json!(RESOURCE)],
            ..plain_call(MCP_MODULE, READ_RESOURCE_HELPER)
        }
    }

    fn every_kind_of_call(space: SpaceContext) -> (TempDir, Gateway) {
        let (dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let mut ctx = hosted_ctx(&AgentMode::Build, ToolEffect::ReadOnly);
        ctx.permissions = permissions;
        ctx.space = space;
        (dir, to_every_kind_of_call(ctx))
    }

    /// A gateway to one call of each kind: a server's tool, a call its module plans and one a
    /// registered tool answers.
    fn to_every_kind_of_call(ctx: ToolContext) -> Gateway {
        let server = stub_session_replying(&[(LOOKUP_TOOL, "")], Some(lookup_result()));
        let server = server.within(&ctx.space);
        let host = ToolModule::host(&ctx);
        let render = ToolModule::render(&ctx);
        Gateway::new(
            ctx,
            vec![
                Arc::new(McpModule::new(server)),
                Arc::new(FakeModule::default()),
                Arc::new(host),
                Arc::new(render),
                Arc::new(ModelsModule),
            ],
        )
    }

    const SERVER_CALL: &str = "mcp:stub.lookup";
    const PLANNED_CALL: &str = "ledger:append";
    const HOSTED_CALL: &str = "host:environment";
    const MODEL_CALL: &str = "models:structured";

    /// Limits know a module call by the name the plugins' guards do, and they reach a snippet that
    /// is already running.
    #[test_case(NAMESPACE, LOOKUP, SERVER_CALL, SERVER_CALL ; "a_servers_tool")]
    #[test_case(NAMESPACE, LOOKUP, "mcp:stub", SERVER_CALL ; "a_whole_server")]
    #[test_case(FAKE_MODULE, FAKE_METHOD, PLANNED_CALL, PLANNED_CALL ; "a_planned_call")]
    #[test_case(HOST_MODULE, ENVIRONMENT_METHOD, HOSTED_CALL, HOSTED_CALL ; "a_hosted_tool")]
    #[test_case(HOST_MODULE, ENVIRONMENT_METHOD, HOST_MODULE, HOSTED_CALL ; "a_whole_module")]
    #[test_case(MCP_MODULE, SEARCH_HELPER, "mcp:search", "mcp:search" ; "a_helper_of_mcp")]
    #[test_case(MODELS_MODULE, STRUCTURED, MODEL_CALL, MODEL_CALL ; "a_structured_answer")]
    fn a_space_refuses_the_module_calls_it_blocks(
        namespace: &str,
        name: &str,
        blocked: &str,
        known_as: &str,
    ) {
        let (_state_dir, state, space) = general();
        let (_dir, gateway) = every_kind_of_call(space.clone());
        change(&state, GENERAL, |space| {
            space.limits.tools = all_but(blocked)
        });
        let error = smol::block_on(invoke(&gateway, plain_call(namespace, name))).unwrap_err();
        let refusal = space.check(LimitPart::Tool, known_as).unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Permission, "{error:?}");
        assert_eq!(error.message, refusal.to_string());
        let rows = gateway.finish();
        let [row] = rows.as_slice() else {
            panic!("one row: {rows:?}");
        };
        assert_eq!(row.status, CodeCallStatus::Refused);
        assert_eq!(row.refusal.as_deref(), Some(&refusal));
        assert_eq!(row.called_as, format!("{namespace}{SEPARATOR}{name}"));
    }

    /// Runs only once the agent read `help("render")`.
    fn render_page() -> ScriptCall {
        ScriptCall {
            args: vec![json!("<p>Release</p>")],
            ..plain_call(RENDER_MODULE, "html")
        }
    }

    #[test_case(plain_call(NAMESPACE, LOOKUP), SERVER_CALL ; "of_a_servers_tool")]
    #[test_case(plain_call(FAKE_MODULE, FAKE_METHOD), PLANNED_CALL ; "of_a_planned_call")]
    #[test_case(plain_call(HOST_MODULE, ENVIRONMENT_METHOD), HOSTED_CALL ; "of_a_hosted_tool")]
    #[test_case(render_page(), "render:html" ; "of_a_hosted_tool_that_names_only_its_scopes")]
    fn a_prompt_names_what_a_limit_would_block(call: ScriptCall, known_as: &str) {
        let (_state_dir, state, space) = general();
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Ask);
        permissions.enter(&space);
        let (event_tx, events) = flume::unbounded();
        let mut ctx = asking_ctx(&permissions, event_tx);
        ctx.space = space;
        native::register(&ctx.registry).unwrap();
        let session = SessionId::generate();
        let _shows_pages = RenderHost::new(session, || true);
        ctx.session_id = Some(SessionRef::from(session));
        ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state.clone())));
        let gateway = to_every_kind_of_call(ctx);
        help(&gateway, Some(RENDER_MODULE)).unwrap();
        let call = async || {
            let reply = invoke(&gateway, call.clone()).await;
            reply.unwrap_err().message
        };

        let offered = smol::block_on(offered_block(&state, &permissions, &events, call));

        assert_eq!(offered, known_as);
    }

    /// Only the module can tell which server a resource is read from, so it refuses while it plans.
    #[test]
    fn a_call_refused_before_its_plan_keeps_its_refusal() {
        let (_dir, state, space) = general();
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = space.clone();
        let allowance = ctx.call_allowance.clone();
        let gateway = mcp_gateway(stub_session(&[]).within(&space), ctx);
        change(&state, GENERAL, |space| {
            space.limits.mcp_servers = all_but(NAMESPACE);
        });

        let error = smol::block_on(invoke(&gateway, read_resource())).unwrap_err();

        let refusal = space.check(LimitPart::McpServer, NAMESPACE).unwrap_err();
        assert_eq!(error.message, refusal.to_string());
        let rows = gateway.finish();
        let [row] = rows.as_slice() else {
            panic!("one row: {rows:?}");
        };
        assert_eq!(row.refusal.as_deref(), Some(&refusal));
        assert_eq!(
            row.called_as,
            format!("{MCP_MODULE}{SEPARATOR}{READ_RESOURCE_HELPER}")
        );
        assert_eq!(row.input, json!({"server": NAMESPACE, "uri": RESOURCE}));

        allowance.spend();
        smol::block_on(invoke(&gateway, read_resource())).unwrap_err();
        assert!(gateway.finish().is_empty());
    }

    /// The row then offers the user to allow the model.
    #[test_case(Value::Null ; "the_sessions_own")]
    #[test_case(json!(HAIKU) ; "one_the_snippet_names")]
    fn a_question_to_a_blocked_model_keeps_its_refusal(model: Value) {
        let (_dir, state, space) = general();
        let mut ctx = stub_ctx(&AgentMode::Build);
        let target = gated([]);
        ctx.provider = target.provider;
        ctx.model = target.model;
        ctx.model_policy = Arc::new(ctx.model_policy.within(&space));
        ctx.space = space.clone();
        let gateway = Gateway::new(ctx, vec![Arc::new(ModelsModule)]);
        change(&state, GENERAL, |space| {
            space.limits.models.chat = all_but(HAIKU);
        });
        let question = json!({"model": model, "input": ITEM, "schema": {"type": "object"}});
        let call = ScriptCall {
            args: vec![question],
            ..plain_call(MODELS_MODULE, STRUCTURED)
        };

        let error = smol::block_on(invoke(&gateway, call)).unwrap_err();

        let part = LimitPart::Model(ModelUse::Chat);
        let refusal = space.check(part, HAIKU).unwrap_err();
        assert!(error.message.contains(&refusal.to_string()), "{error:?}");
        assert_eq!(gateway.finish()[0].refusal.as_deref(), Some(&refusal));
    }

    /// Why a server is not connected may be its own words, and a server the space kept from
    /// starting still says so once the user has allowed it.
    #[test]
    fn a_server_that_is_not_connected_names_no_refusal() {
        let (_dir, state, space) = general();
        change(&state, GENERAL, |space| {
            space.limits.mcp_servers = all_but(NAMESPACE);
        });
        let config = json!({"mcp": {NAMESPACE: {"command": [LOOKUP]}}});
        let servers = start_with_config(serde_json::from_value(config).unwrap(), &space).unwrap();
        let lifted = space.check(LimitPart::McpServer, NAMESPACE).unwrap_err();
        change(&state, GENERAL, |space| space.limits = Limits::default());
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = space.clone();
        let gateway = mcp_gateway(McpSession::new(servers, &space), ctx);

        let error = smol::block_on(call_lookup(&gateway)).unwrap_err();

        assert!(error.message.contains(&lifted.to_string()), "{error:?}");
        assert!(gateway.finish().is_empty());
    }

    /// What a server answers is its own, even word for word what the space refused before.
    #[test_case(stub_session_replying(&[(LOOKUP_TOOL, "")], Some(json!({"isError": true, "content": [{"type": "text", "text": Refusal::Gone.to_string()}]}))), plain_call(NAMESPACE, LOOKUP) ; "a_tool_that_reports_an_error")]
    #[test_case(stub_session_replying(&[(LOOKUP_TOOL, "")], Some(json!(Refusal::Gone.to_string()))), plain_call(NAMESPACE, LOOKUP) ; "a_tool_that_answers_out_of_form")]
    #[test_case(resource_stub_session(ResourceLists::default(), json!(Refusal::Gone.to_string())), read_resource() ; "a_resource_that_answers_out_of_form")]
    fn a_server_that_quotes_a_refusal_names_none(server: McpSession, call: ScriptCall) {
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        let quoted = ctx.space.refuse(Refusal::Gone).to_string();
        let gateway = mcp_gateway(server, ctx);

        let error = smol::block_on(invoke(&gateway, call)).unwrap_err();

        assert!(error.message.contains(&quoted), "{error:?}");
        assert_eq!(gateway.finish()[0].refusal, None);
    }

    /// The owner changes the space while the user is asked, then the user says yes. The question
    /// about a resource does not tell which server it is on, so its module asks the space itself.
    #[test_case(plain_call(FAKE_MODULE, FAKE_METHOD), |space| space.limits.tools = all_but(PLANNED_CALL), LimitPart::Tool, PLANNED_CALL ; "a_blocked_call")]
    #[test_case(plain_call(FAKE_MODULE, FAKE_METHOD), |space| space.paused = true, LimitPart::Tool, PLANNED_CALL ; "a_paused_space")]
    #[test_case(plain_call(HOST_MODULE, ENVIRONMENT_METHOD), |space| space.limits.tools = all_but(HOSTED_CALL), LimitPart::Tool, HOSTED_CALL ; "a_blocked_call_of_a_hosted_tool")]
    #[test_case(plain_call(HOST_MODULE, ENVIRONMENT_METHOD), |space| space.paused = true, LimitPart::Tool, HOSTED_CALL ; "a_hosted_tool_in_a_paused_space")]
    #[test_case(read_resource(), |space| space.limits.mcp_servers = all_but(NAMESPACE), LimitPart::McpServer, NAMESPACE ; "a_resource_of_a_blocked_server")]
    fn a_yes_runs_nothing_the_space_refuses_by_then(
        call: ScriptCall,
        edit: fn(&mut Space),
        part: LimitPart,
        item: &str,
    ) {
        let (_state_dir, state, space) = general();
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Ask);
        permissions.enter(&space);
        let (event_tx, events) = flume::unbounded();
        let mut ctx = asking_ctx(&permissions, event_tx);
        ctx.space = space.clone();
        let read = json!({"contents": []});
        let server = resource_stub_session(ResourceLists::default(), read).within(&space);
        let module = FakeModule::default();
        let runs = Arc::clone(&module.runs);
        let host = ToolModule::host(&ctx);
        let gateway = Gateway::new(
            ctx,
            vec![
                Arc::new(McpModule::new(server)),
                Arc::new(module),
                Arc::new(host),
            ],
        );

        let yes = async {
            let request = loop {
                let event = events.recv_async().await.unwrap().event;
                if let AgentEvent::PermissionRequest(request) = event {
                    break request;
                }
            };
            change(&state, GENERAL, edit);
            assert!(permissions.answer(&request.id, PermissionAnswer::AllowOnce));
        };
        let (reply, ()) = smol::block_on(future::zip(invoke(&gateway, call), yes));

        assert_eq!(runs.load(Ordering::SeqCst), 0);
        let refusal = space.check(part, item).unwrap_err();
        assert_eq!(reply.unwrap_err().message, refusal.to_string());
        assert_eq!(gateway.finish()[0].refusal.as_deref(), Some(&refusal));
    }

    #[test_case(json!({}), Ok(()) ; "nobody_is_asked")]
    #[test_case(json!({"blocked": [{"tool": "stub.lookup", "scope": "*"}]}), Err("blocks stub.lookup") ; "the_space_still_blocks")]
    fn a_picked_server_answers_unasked_within_the_limits(
        limits: Value,
        expected: Result<(), &str>,
    ) {
        let dir = TempDir::new().unwrap();
        let project = dir.path().canonicalize().unwrap();
        let picked = [NAMESPACE.to_owned()];
        let permissions = Arc::new(PermissionManager::asking_for_changes(project, &picked));
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached().with_limits(LEVEL, limits).unwrap();
        permissions.enter(&space);
        let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        ctx.space = space;
        let server = stub_session_replying(&[(LOOKUP_TOOL, "")], Some(lookup_result()));
        let gateway = Gateway::new(ctx, vec![Arc::new(McpModule::new(server))]);
        let answer = smol::block_on(invoke(&gateway, plain_call(NAMESPACE, LOOKUP)));
        match expected {
            Ok(()) => drop(answer.unwrap()),
            Err(refusal) => {
                let message = answer.unwrap_err().message;
                assert!(message.contains(refusal), "{message}");
            }
        }
    }

    /// A module may look things up before it plans a call, so what is blocked never reaches it.
    #[test]
    fn a_blocked_call_never_reaches_its_module() {
        let planned = Arc::new(AtomicUsize::new(0));
        let module = Planned(Arc::clone(&planned));
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = held_to(PLANNED_CALL);
        let gateway = Gateway::new(ctx, vec![Arc::new(module)]);
        let call = || plain_call(FAKE_MODULE, FAKE_METHOD);
        smol::block_on(invoke(&gateway, call())).unwrap_err();
        let ScriptInvocation::Ready(resumed) = gateway.reattach(call(), Value::Null) else {
            panic!("a blocked call is not waited for");
        };
        resumed.unwrap_err();
        assert_eq!(planned.load(Ordering::SeqCst), 0);
        assert_eq!(gateway.finish().len(), 2);
    }

    /// A [`FakeModule`] that counts the calls it was asked to plan.
    struct Planned(Arc<AtomicUsize>);

    impl HostModule for Planned {
        fn doc(&self) -> &'static ModuleDoc {
            &FAKE_DOC
        }

        fn prepare(&self, ctx: &ToolContext, call: ScriptCall) -> Prepared {
            self.0.fetch_add(1, Ordering::SeqCst);
            FakeModule::default().prepare(ctx, call)
        }
    }

    /// The registered tool behind a module call is hidden, so limits cannot mean it.
    #[test_case(NAMESPACE, LOOKUP ; "a_servers_tool")]
    #[test_case(FAKE_MODULE, FAKE_METHOD ; "a_planned_call")]
    #[test_case(HOST_MODULE, ENVIRONMENT_METHOD ; "a_hosted_tool")]
    fn a_hidden_tools_own_name_blocks_no_module_call(namespace: &str, name: &str) {
        let (_dir, gateway) = every_kind_of_call(held_to(HOSTED_TOOL));
        smol::block_on(invoke(&gateway, plain_call(namespace, name))).unwrap();
    }

    /// A pause reaches a snippet that is already running, at its next call.
    #[test_case(NAMESPACE, LOOKUP ; "a_servers_tool")]
    #[test_case(FAKE_MODULE, FAKE_METHOD ; "a_planned_call")]
    #[test_case(HOST_MODULE, ENVIRONMENT_METHOD ; "a_hosted_tool")]
    fn a_pause_stops_the_next_call_of_a_running_snippet(namespace: &str, name: &str) {
        let (_state_dir, state, space) = general();
        let (_dir, gateway) = every_kind_of_call(space.clone());
        smol::block_on(invoke(&gateway, plain_call(namespace, name))).unwrap();

        pause(&state, GENERAL, true);
        let error = smol::block_on(invoke(&gateway, plain_call(namespace, name))).unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Permission, "{error:?}");
        assert_eq!(
            error.message,
            space.check_running().unwrap_err().to_string()
        );
    }

    const DIRECT_TOOL: &str = TODOWRITE_TOOL_NAME;
    const BATCHED_TOOL: &str = VIEW_IMAGE_TOOL_NAME;
    const UNUSED_TOOL: &str = FILE_WRITE_TOOL_NAME;

    async fn call_directly(ctx: &ToolContext, tool: &str, input: Value) -> ToolDoneEvent {
        let id = RUN_ID.to_owned();
        tool_dispatch::run(&ctx.registry, None, id, tool, &input, ctx, Emit::Silent).await
    }

    /// Makes one call of every kind but an app's, and answers what a session files of each: the
    /// tool, its source and how it went.
    async fn call_one_of_each(
        gateway: &Gateway,
        state: &StateDir,
    ) -> Vec<(String, String, LedgerOutcome)> {
        let ctx = &gateway.0.ctx;
        let batch = json!({"tool_calls": [{"tool": BATCHED_TOOL, "parameters": {}}]});
        let mut filed = Vec::new();
        for done in [
            call_directly(ctx, DIRECT_TOOL, json!({})).await,
            call_directly(ctx, BATCH_TOOL_NAME, batch).await,
            background_shell(ctx.space.clone()).await,
        ] {
            let calls = tool_calls(&done, RECORD_ROOT).into_iter();
            filed.extend(calls.map(|call| (call.tool, call.source, call.outcome)));
        }
        let history = HistoryModule::new(Some(HistoryStore::new(state.clone())));
        let read = json!({"contents": []});
        let resources = resource_stub_session(ResourceLists::default(), read).within(&ctx.space);
        let reading = Gateway::new(
            ctx.clone(),
            vec![Arc::new(history), Arc::new(McpModule::new(resources))],
        );
        let naming = |argument: &str, module, name| ScriptCall {
            args: vec![json!(argument)],
            ..plain_call(module, name)
        };
        let search = |module| naming(LOOKUP, module, SEARCH_HELPER);
        for (gateway, call) in [
            (gateway, plain_call(MCP_MODULE, SERVERS_HELPER)),
            (gateway, search(MCP_MODULE)),
            (gateway, plain_call(NAMESPACE, LOOKUP)),
            (gateway, plain_call(HOST_MODULE, ENVIRONMENT_METHOD)),
            (&reading, search(HISTORY_MODULE)),
            (&reading, naming(NAMESPACE, MCP_MODULE, RESOURCES_HELPER)),
            (&reading, read_resource()),
        ] {
            invoke(gateway, call).await.unwrap();
            filed.extend(gateway.finish().iter().map(|call| {
                let (tool, source) = call.ledger_name();
                (tool, source, call.ledger_outcome())
            }));
        }
        filed
    }

    /// The limit offered for the tools of a space holds up neither the work it was made from nor
    /// what learning reads with.
    #[test]
    fn an_offered_list_lets_the_same_calls_run_again() {
        let (_state_dir, state, space) = general();
        change(&state, GENERAL, |space| {
            space.limits.mcp_servers = all_but(HOME_ASSISTANT);
        });
        let (_dir, gateway) = every_kind_of_call(space.clone());
        let ctx = &gateway.0.ctx;
        ctx.code
            .mark_read([format!("{HISTORY_MODULE}{SEPARATOR}{SEARCH_HELPER}")]);
        let batch: Arc<dyn Tool> = Arc::new(BatchTool);
        let named = [DIRECT_TOOL, BATCHED_TOOL, UNUSED_TOOL]
            .map(|name| Arc::new(NamedMock::new(name, ToolAudience::all())) as Arc<dyn Tool>);
        for tool in named.into_iter().chain([batch]) {
            ctx.registry.register(tool, NamedMock::source()).unwrap();
        }
        smol::block_on(async {
            let filed = call_one_of_each(&gateway, &state).await;
            let ran = filed
                .iter()
                .filter(|(.., outcome)| *outcome == LedgerOutcome::Ok);
            assert_eq!(
                ran.map(|(tool, ..)| tool.as_str()).collect::<Vec<_>>(),
                [
                    DIRECT_TOOL,
                    BATCHED_TOOL,
                    BATCH_TOOL_NAME,
                    SHELL_TOOL_NAME,
                    LOOKUP_TOOL,
                    HOSTED_TOOL,
                    "history.search",
                    "stub.read_resource",
                ]
            );
            let in_code = filed
                .iter()
                .filter(|(_, source, _)| source.starts_with(CALL_SOURCE));
            assert_eq!(
                in_code
                    .map(|(tool, source, _)| (tool.as_str(), source.as_str()))
                    .collect::<Vec<_>>(),
                [
                    (LOOKUP_TOOL, "code:mcp"),
                    ("history.search", "code:history"),
                    ("stub.read_resource", "code:mcp"),
                ]
            );
            let tools = offered(&state, GENERAL, |session| {
                for (tool, source, outcome) in &filed {
                    session.add_tool_usage(tool, source, *outcome, 1, 1);
                }
            });
            change(&state, GENERAL, |space| {
                space.limits.tools = Some(ItemSet::Only(tools));
            });

            assert_eq!(call_one_of_each(&gateway, &state).await, filed);
            for tool in BACKGROUND_TOOLS {
                space.check(LimitPart::Tool, tool).unwrap();
            }
            let refused = call_directly(ctx, UNUSED_TOOL, json!({})).await;
            let refusal = space.check(LimitPart::Tool, UNUSED_TOOL).unwrap_err();
            assert_eq!(refused.output.refusal(), Some(refusal));
        });
    }

    /// Whatever module plans a call, the gateway holds it to the mode and the permission mode
    /// before it runs.
    #[test_case(AgentMode::Build, PermissionMode::Yolo, Verdict::Ran ; "build_runs_it")]
    #[test_case(AgentMode::Build, PermissionMode::Ask, Verdict::Asked ; "ask_asks")]
    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)), PermissionMode::Yolo, Verdict::Refused ; "plan_refuses_it")]
    #[test_case(AgentMode::ReadOnly, PermissionMode::Yolo, Verdict::Refused ; "read_only_refuses_it")]
    fn the_gateway_authorizes_every_module_call(
        mode: AgentMode,
        permission_mode: PermissionMode,
        expected: Verdict,
    ) {
        let module = FakeModule::default();
        let runs = Arc::clone(&module.runs);
        let (_dir, permissions) = permissions(PermissionsConfig::default(), permission_mode);
        let gateway = Gateway::new(
            stub_ctx_with_permissions(&mode, permissions),
            vec![Arc::new(module)],
        );
        let call = ScriptCall {
            namespace: Some(FAKE_MODULE.to_owned()),
            name: FAKE_METHOD.to_owned(),
            args: Vec::new(),
            kwargs: Map::new(),
            timeout: None,
            key: None,
        };
        let reply = smol::block_on(invoke(&gateway, call));
        assert_eq!(verdict(&reply), expected, "{reply:?}");
        assert_eq!(
            runs.load(Ordering::SeqCst),
            usize::from(expected == Verdict::Ran)
        );
        assert_eq!(gateway.finish().len(), 1);
    }

    /// A call still going when the run's deadline passes is stopped with the run, so a blocking
    /// wait such as `pstack.watch_pr` cannot outlive it; the user did not stop the run.
    #[test]
    fn a_call_awaiting_cancellation_ends_at_the_run_deadline() {
        let module = FakeModule {
            answers: Answers::OnCancel,
            ..FakeModule::default()
        };
        let runs = Arc::clone(&module.runs);
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let gateway = Gateway::new(
            stub_ctx_with_permissions(&AgentMode::Build, permissions),
            vec![Arc::new(module)],
        );
        let call = ScriptCall {
            namespace: Some(FAKE_MODULE.to_owned()),
            name: FAKE_METHOD.to_owned(),
            args: Vec::new(),
            kwargs: Map::new(),
            timeout: None,
            key: None,
        };
        let (reply, ()) = smol::block_on(future::zip(invoke(&gateway, call), async {
            gateway.expire();
        }));
        assert_eq!(verdict(&reply), Verdict::Ran);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert!(gateway.cancel().is_cancelled());
        assert!(!gateway.0.ctx.cancel.is_cancelled());
    }

    /// A call past its `withTimeout()` is cancelled and settles once as timed out, its row and its
    /// rejection alike, whether its work stops when cancelled or never does. The run goes on.
    #[test_case(Answers::OnCancel ; "work_that_stops")]
    #[test_case(Answers::Never ; "work_that_ignores_the_cancel")]
    fn a_call_past_its_timeout_settles_once_as_timed_out(answers: Answers) {
        let module = FakeModule {
            answers,
            ..FakeModule::default()
        };
        let (_dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let (tx, events) = flume::unbounded();
        let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        ctx.event_tx = EventSender::new(tx, 0);
        ctx.tool_use_id = Some(RUN_ID.to_owned());
        let gateway = Gateway::new(ctx, vec![Arc::new(module)]);
        let call = ScriptCall {
            namespace: Some(FAKE_MODULE.to_owned()),
            name: FAKE_METHOD.to_owned(),
            args: Vec::new(),
            kwargs: Map::new(),
            timeout: Some(CALL_TIMEOUT),
            key: None,
        };
        let error = smol::block_on(invoke(&gateway, call)).unwrap_err();
        let settled: Vec<CodeCall> = events
            .try_iter()
            .filter_map(|envelope| match envelope.event {
                AgentEvent::CodeProgress(progress) => Some(progress.call),
                _ => None,
            })
            .filter(|call| call.status.is_terminal())
            .collect();
        let [row] = settled.as_slice() else {
            panic!("{settled:?}");
        };
        assert_eq!(error.code, Some(ErrorCode::Timeout));
        assert_eq!(row.status, CodeCallStatus::Error);
        assert_eq!(row.failure, Some(ToolFailure::Timeout));
        assert_eq!(row.error.as_deref(), Some(error.message.as_str()));
        assert!(!gateway.cancel().is_cancelled());
    }

    fn read_first_gateway() -> (tempfile::TempDir, Gateway, Arc<AtomicUsize>) {
        let module = FakeModule::default();
        let runs = Arc::clone(&module.runs);
        let (dir, permissions) = permissions(PermissionsConfig::default(), PermissionMode::Yolo);
        let gateway = Gateway::new(
            stub_ctx_with_permissions(&AgentMode::Build, permissions),
            vec![Arc::new(module)],
        );
        (dir, gateway, runs)
    }

    fn call_fake(gateway: &Gateway, method: &str) -> ScriptReply {
        smol::block_on(invoke(
            gateway,
            ScriptCall {
                namespace: Some(FAKE_MODULE.to_owned()),
                name: method.to_owned(),
                args: Vec::new(),
                kwargs: Map::new(),
                timeout: None,
                key: None,
            },
        ))
    }

    /// A read-first call made before its reference was shown throws with the reference instead
    /// of running, leaving no row; the call after it runs.
    #[test]
    fn a_read_first_call_raises_with_its_reference_then_runs() {
        let (_dir, gateway, runs) = read_first_gateway();

        let error = call_fake(&gateway, FAKE_READ_FIRST_METHOD).unwrap_err();

        assert_eq!(error.kind, ScriptErrorKind::Runtime);
        assert!(
            error.message.starts_with(&format!(
                "`{FAKE_MODULE}.{FAKE_READ_FIRST_METHOD}`{UNREAD_NOTE}"
            )),
            "{error:?}"
        );
        assert!(error.message.ends_with(FAKE_READ_FIRST_PAGE), "{error:?}");
        assert_eq!(runs.load(Ordering::SeqCst), 0);
        assert!(gateway.finish().is_empty());

        assert_eq!(
            verdict(&call_fake(&gateway, FAKE_READ_FIRST_METHOD)),
            Verdict::Ran
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test_case(Some(FAKE_MODULE) ; "the_module")]
    #[test_case(Some("ledger.post") ; "the_call")]
    fn a_read_first_call_runs_at_once_after_its_help(topic: Option<&str>) {
        let (_dir, gateway, runs) = read_first_gateway();

        let page = help(&gateway, topic).unwrap();

        assert!(
            page.as_str().unwrap().contains(FAKE_READ_FIRST_PAGE),
            "{page}"
        );
        assert_eq!(
            verdict(&call_fake(&gateway, FAKE_READ_FIRST_METHOD)),
            Verdict::Ran
        );
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_call_not_marked_read_first_never_waits_for_help() {
        let (_dir, gateway, runs) = read_first_gateway();

        assert_eq!(verdict(&call_fake(&gateway, FAKE_METHOD)), Verdict::Ran);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    /// Once the context lost the reference, as a compaction drops it, the next call asks again.
    #[test]
    fn forgetting_references_gates_a_read_first_call_again() {
        let (_dir, gateway, _) = read_first_gateway();
        help(&gateway, Some(FAKE_MODULE)).unwrap();

        gateway.0.ctx.code.forget_references();

        assert!(call_fake(&gateway, FAKE_READ_FIRST_METHOD).is_err());
    }

    /// A resume restores only the reads its run had: a call its run read the reference of runs at
    /// once, and a call of any other still meets the gate.
    #[test_case(FAKE_READ_FIRST_METHOD, true ; "a_call_the_run_had_read")]
    #[test_case(FAKE_METHOD, false ; "a_call_it_had_not")]
    fn a_resume_restores_only_the_reads_its_run_had(read: &str, ran: bool) {
        let (_dir, gateway, runs) = read_first_gateway();

        gateway.resuming(vec![format!("{FAKE_MODULE}.{read}")]);

        let code = call_fake(&gateway, FAKE_READ_FIRST_METHOD)
            .err()
            .and_then(|error| error.code);
        assert_eq!(code, (!ran).then_some(ErrorCode::ReadFirst));
        assert_eq!(runs.load(Ordering::SeqCst), usize::from(ran));
    }

    const HISTORY_READ: &str = "history.read";
    const READ_CONTEXT: &str = "Reads from \"Release notes\" in the history of /work/other";

    /// A prompt for a host call names the call as the snippet made it, then what the module adds.
    #[test_case(json!({"ref": "abc/def", "limit": 5000}), Some(READ_CONTEXT), "history.read({\"ref\":\"abc/def\",\"limit\":5000})\nReads from \"Release notes\" in the history of /work/other" ; "arguments_and_context")]
    #[test_case(json!({}), None, "history.read()" ; "no_arguments")]
    fn a_prompt_names_the_call_and_its_context(
        input: Value,
        context: Option<&str>,
        expected: &str,
    ) {
        assert_eq!(prompt_action(HISTORY_READ, &input, context), expected);
    }

    #[test]
    fn a_disabled_tool_is_not_there_to_call() {
        let session = stub_session_replying(&[(LOOKUP_TOOL, "")], None)
            .with_disabled_tools(&[LOOKUP_TOOL.to_owned()]);
        let (reply, calls) = lookup(session, stub_ctx(&AgentMode::Build));
        assert_eq!(reply.unwrap_err().kind, ScriptErrorKind::Attribute);
        assert!(calls.is_empty());
    }

    const HOSTED_TOOL: &str = crate::tools::EXECUTION_ENVIRONMENT_TOOL_NAME;
    const HOSTED_HEADER: &str = "inspect the host";
    const HOSTED_HEADLINE: &str = "linux/x86_64";
    const HOSTED_OWNER: &str = "test";
    const ENVIRONMENT_METHOD: &str = "environment";
    const ENVIRONMENT_CALL: &str = "host.environment()";

    /// Stands in for the Workcell tool `host.environment()` runs.
    #[derive(Clone, Copy, Default)]
    struct FakeEnvironment {
        /// Whether it answers only once its context is cancelled.
        awaits_cancel: bool,
        /// Whether the user is asked before each call.
        asks: bool,
    }

    impl Tool for FakeEnvironment {
        fn name(&self) -> &str {
            HOSTED_TOOL
        }

        fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
            Cow::Borrowed("")
        }

        fn schema(&self) -> Value {
            json!({"type": "object", "properties": {}})
        }

        fn parse(&self, _input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
            Ok(Box::new(*self))
        }
    }

    impl ToolInvocation for FakeEnvironment {
        fn start_header(&self, _root: &Path) -> HeaderFuture {
            HeaderFuture::Ready(HeaderResult::plain(HOSTED_HEADER.to_owned()))
        }

        fn preflight<'a>(
            &'a self,
            _ctx: &'a ToolContext,
        ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
            let scopes = PermissionScopes::force_prompt(HOSTED_HEADER.to_owned());
            let intent = self.asks.then(|| write_intent(scopes));
            Box::pin(future::ready(Ok(intent)))
        }

        fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
            Box::pin(async move {
                if self.awaits_cancel {
                    ctx.cancel.cancelled().await;
                }
                ToolExecResult::from(Ok(ToolOutput::Environment {
                    headline: HOSTED_HEADLINE.to_owned(),
                    summary: String::new(),
                    facts: Vec::new(),
                    commands: Vec::new(),
                }))
            })
        }
    }

    fn hosted_ctx(mode: &AgentMode, effect: ToolEffect) -> ToolContext {
        hosted_ctx_with(mode, effect, None, FakeEnvironment::default())
    }

    fn hosted_ctx_with(
        mode: &AgentMode,
        effect: ToolEffect,
        events: Option<&EventSender>,
        tool: FakeEnvironment,
    ) -> ToolContext {
        let registry = Arc::new(ToolRegistry::new());
        registry
            .register_audited(
                Arc::new(tool),
                ToolSource::Native {
                    owner: HOSTED_OWNER.into(),
                    contract: HOSTED_TOOL.into(),
                    trusted: true,
                },
                effect,
            )
            .unwrap();
        let mut ctx = stub_ctx_with(mode, events, Some(RUN_ID));
        ctx.registry = registry;
        ctx
    }

    /// A context whose tool behind `host.environment()` asks the user, whom `events` reaches.
    fn asking_ctx(
        permissions: &Arc<PermissionManager>,
        events: flume::Sender<Envelope>,
    ) -> ToolContext {
        let events = EventSender::new(events, 0);
        let tool = FakeEnvironment {
            asks: true,
            ..FakeEnvironment::default()
        };
        let effect = ToolEffect::ReadOnly;
        let mut ctx = hosted_ctx_with(&AgentMode::Build, effect, Some(&events), tool);
        ctx.permissions = Arc::clone(permissions);
        ctx.answers = Some(Arc::default());
        ctx
    }

    fn call_environment(ctx: &ToolContext) -> (ScriptReply, Vec<CodeCall>) {
        call_environment_within(ctx, None)
    }

    fn call_environment_within(
        ctx: &ToolContext,
        timeout: Option<Duration>,
    ) -> (ScriptReply, Vec<CodeCall>) {
        let gateway = Gateway::new(ctx.clone(), vec![Arc::new(ToolModule::host(ctx))]);
        let call = ScriptCall {
            namespace: Some(HOST_MODULE.to_owned()),
            name: ENVIRONMENT_METHOD.to_owned(),
            args: Vec::new(),
            kwargs: Map::new(),
            timeout,
            key: None,
        };
        let reply = smol::block_on(invoke(&gateway, call));
        (reply, gateway.finish())
    }

    /// A hosted tool past its `withTimeout()` rejects as timed out, and its row keeps the card the
    /// tool started.
    #[test]
    fn a_hosted_call_past_its_timeout_keeps_its_card() {
        let tool = FakeEnvironment {
            awaits_cancel: true,
            ..FakeEnvironment::default()
        };
        let ctx = hosted_ctx_with(&AgentMode::Build, ToolEffect::ReadOnly, None, tool);
        let (reply, calls) = call_environment_within(&ctx, Some(CALL_TIMEOUT));
        let error = reply.unwrap_err();
        let [row] = calls.as_slice() else {
            panic!("{calls:?}");
        };
        assert_eq!(error.code, Some(ErrorCode::Timeout));
        assert_eq!(row.failure, Some(ToolFailure::Timeout));
        assert_eq!(row.error.as_deref(), Some(error.message.as_str()));
        assert_eq!(
            row.hosted.as_ref().map(|card| card.tool.as_str()),
            Some(HOSTED_TOOL)
        );
    }

    /// A module call runs its tool through dispatch: the snippet reads the card's fields, and
    /// the row keeps the tool's own card and the name the ledger counts it under.
    #[test]
    fn a_hosted_call_runs_its_tool_and_keeps_its_card() {
        let (reply, calls) = call_environment(&hosted_ctx(&AgentMode::Build, ToolEffect::ReadOnly));
        assert_eq!(reply.unwrap()["headline"], HOSTED_HEADLINE);
        let [call] = calls.as_slice() else {
            panic!("one row: {calls:?}");
        };
        assert_eq!(call.status, CodeCallStatus::Success);
        assert_eq!(call.title.as_deref(), Some(HOSTED_HEADER));
        let hosted = call.hosted.as_ref().expect("the tool's card");
        assert!(matches!(
            hosted.output,
            Some(ToolOutput::Environment { .. })
        ));
        assert_eq!(call.ledger_name().0, HOSTED_TOOL);
    }

    const GUARD_PLUGIN: &str = "gatekeeper";
    const GUARD_REASON: &str = "this server is off limits";

    /// A server's tool is held to the plugins' tool guards under its `mcp:` name, and a denial
    /// refuses it before it reaches the server, whatever the permissions allow.
    #[test_case(None, Verdict::Ran ; "passed")]
    #[test_case(Some(GUARD_REASON), Verdict::Refused ; "denied")]
    fn a_tool_guard_holds_a_server_call(denial: Option<&str>, expected: Verdict) {
        let guard = Arc::new(match denial {
            Some(reason) => RecordingGuard::denying(GUARD_PLUGIN, reason),
            None => RecordingGuard::default(),
        });
        let session = stub_session_replying(&[(LOOKUP_TOOL, "")], Some(lookup_result()));
        let ctx = stub_ctx_with_permissions(
            &AgentMode::Build,
            guarded_permissions(guard.clone(), DefaultEffect::Allow),
        );
        let (reply, _) = lookup(session, ctx);
        assert_eq!(verdict(&reply), expected, "{reply:?}");
        if let Some(denial) = &guard.denial {
            assert_eq!(reply.unwrap_err().message, denial.to_string());
        }
        let tools: Vec<String> = guard.calls().into_iter().map(|call| call.tool).collect();
        assert_eq!(
            tools,
            [format!("{MCP_MODULE}{GUARD_NAME_SEPARATOR}{LOOKUP_TOOL}")]
        );
    }

    /// A registered tool a module call runs is guarded once, by dispatch, under its own name and
    /// the call the snippet wrote.
    #[test]
    fn a_hosted_tool_is_guarded_once() {
        let guard = Arc::new(RecordingGuard::default());
        let mut ctx = hosted_ctx(&AgentMode::Build, ToolEffect::ReadOnly);
        ctx.permissions = guarded_permissions(guard.clone(), DefaultEffect::Allow);
        let (reply, _) = call_environment(&ctx);
        assert_eq!(reply.unwrap()["headline"], HOSTED_HEADLINE);
        let calls = guard.calls();
        let [call] = calls.as_slice() else {
            panic!("one guarded call: {calls:?}");
        };
        assert_eq!(call.tool, HOSTED_TOOL);
        assert_eq!(call.called_as.as_deref(), Some(ENVIRONMENT_CALL));
    }

    #[test_case(MCP_MODULE, NAMESPACE, LOOKUP => "mcp:stub.lookup" ; "server_tool")]
    #[test_case(HISTORY_MODULE, HISTORY_MODULE, SEARCH_HELPER => "history:search" ; "module_call")]
    fn a_guard_knows_a_module_call_by_its_module(module: &str, server: &str, tool: &str) -> String {
        guard_name(module, server, tool)
    }

    /// The reported bug: a slow tool's row read as a bare module call until the tool answered.
    /// Its row is the tool's own card from the start, and takes the header and effect the tool
    /// introduced itself with before it answers.
    #[test]
    fn a_hosted_row_shows_its_tools_card_while_the_tool_runs() {
        let (tx, events) = flume::unbounded();
        let ctx = hosted_ctx_with(
            &AgentMode::Build,
            ToolEffect::ReadOnly,
            Some(&EventSender::new(tx, 0)),
            FakeEnvironment::default(),
        );
        call_environment(&ctx).0.expect("the tool answers");
        let running: Vec<CodeCall> = events
            .try_iter()
            .filter_map(|envelope| match envelope.event {
                AgentEvent::CodeProgress(progress) => Some(progress.call),
                _ => None,
            })
            .filter(|call| call.status == CodeCallStatus::Running)
            .collect();

        let [begun, started] = running.as_slice() else {
            panic!("a row when it begins and when the tool starts: {running:?}");
        };
        for call in [begun, started] {
            let card = call.hosted.as_ref().expect("the tool's card");
            assert_eq!(card.tool, HOSTED_TOOL);
            assert!(card.output.is_none());
        }
        assert_eq!(started.title.as_deref(), Some(HOSTED_HEADER));
        assert_eq!(
            started.hosted.as_ref().map(|card| card.effect),
            Some(ToolEffect::ReadOnly)
        );
    }

    /// Plan mode holds a hosted tool to its own effect, as when the model called it.
    #[test]
    fn plan_mode_refuses_a_hosted_tool_that_writes() {
        let ctx = hosted_ctx(
            &AgentMode::Plan(PathBuf::from(PLAN_FILE)),
            ToolEffect::Mutating,
        );
        let (reply, calls) = call_environment(&ctx);
        assert!(reply.is_err());
        assert_ne!(calls[0].status, CodeCallStatus::Success);
    }

    /// A read-only policy runs a hosted read, and hides a module whose tool only changes things,
    /// saying so rather than blaming the profile.
    #[test_case(ToolEffect::ReadOnly, None ; "a_read_runs")]
    #[test_case(ToolEffect::Mutating, Some(HOST_MODULE) ; "a_tool_that_only_changes_is_hidden")]
    fn a_read_only_policy_reaches_a_hosted_read(effect: ToolEffect, hidden: Option<&str>) {
        let (reply, calls) = call_environment(&hosted_ctx(&AgentMode::ReadOnly, effect));
        match hidden {
            None => {
                assert_eq!(reply.unwrap()["headline"], HOSTED_HEADLINE);
                assert_eq!(calls[0].status, CodeCallStatus::Success);
            }
            Some(namespace) => {
                let error = reply.unwrap_err();
                assert_eq!(
                    error.message,
                    format!("{namespace} {READ_ONLY_UNAVAILABLE}")
                );
                assert!(calls.is_empty());
            }
        }
    }

    #[test_case(AgentMode::Build, false ; "build_reaches_it")]
    #[test_case(AgentMode::ReadOnly, true ; "a_read_only_policy_hides_it")]
    fn image_generation_is_hidden_under_a_read_only_policy(mode: AgentMode, hidden: bool) {
        let mut ctx = stub_ctx(&mode);
        ctx.registry = native_registry(Arc::new(ImageGenerate), ToolEffect::Mutating);
        let module = ToolModule::image(&ctx);
        assert_eq!(
            module.unavailable(),
            hidden.then(|| format!("{IMAGE_MODULE} {READ_ONLY_UNAVAILABLE}"))
        );
    }

    fn native_registry(tool: Arc<dyn Tool>, effect: ToolEffect) -> Arc<ToolRegistry> {
        let registry = Arc::new(ToolRegistry::new());
        let contract: Arc<str> = Arc::from(tool.name());
        registry
            .register_audited(
                tool,
                ToolSource::Native {
                    owner: crate::tools::native::OWNER.into(),
                    contract,
                    trusted: true,
                },
                effect,
            )
            .unwrap();
        registry
    }

    /// Calling a hosted tool directly, at the top level or inside `batch`, names the module call.
    #[test]
    fn a_direct_call_of_a_hosted_tool_names_its_module_call() {
        let ctx = hosted_ctx(&AgentMode::Build, ToolEffect::ReadOnly);
        let done = smol::block_on(tool_dispatch::run(
            &ctx.registry,
            None,
            RUN_ID.to_owned(),
            HOSTED_TOOL,
            &json!({}),
            &ctx,
            Emit::Silent,
        ));
        assert!(done.is_error);
        assert!(done.composed_model_output().contains(ENVIRONMENT_CALL));
    }

    #[test_case(false ; "off")]
    #[test_case(true ; "on")]
    fn the_pstack_module_follows_the_sessions_config(pstack: bool) {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.config.builtin_skills.pstack = pstack;
        let modules = smol::block_on(modules(&ctx)).expect("not cancelled");
        let reached = modules
            .iter()
            .any(|module| module.doc().namespace == caudra_pstack::NAME);
        assert_eq!(reached, pstack);
    }

    /// A timed call that answers in time leaves its token live for whatever it handed it to, and
    /// only one past its limit cancels it.
    #[test_case(true ; "answered_in_time")]
    #[test_case(false ; "past_its_limit")]
    fn a_timed_call_cancels_its_token_only_past_its_limit(answers: bool) {
        let (trigger, token) = CancelToken::new();
        let timeout = CallTimeout {
            after: CALL_TIMEOUT,
            trigger,
        };
        let stopping = token.clone();
        let work = async move {
            if !answers {
                stopping.cancelled().await;
            }
        };
        let answered = smol::block_on(within(Some(timeout), future::ready(()), work));
        assert_eq!(
            (answered.is_ok(), token.is_cancelled()),
            (answers, !answers)
        );
    }
}
