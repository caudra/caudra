//! One learner or dreamer run: a headless, read-only child agent on its
//! model job that reads what it is shown, corroborates it through `history`
//! in `code` and the project's files, and reports through `structured_output`.
//! Past its history calls or its file reads, each counted apart, its further
//! calls of that kind are refused. A run that goes on calling, or reaches its
//! token or time cap, is stopped and asked once more, with no tools left, for
//! the report it can support so far.
//! Its conversation never reaches the session:
//! its history lives in memory only, its events reach the frontends only as
//! [`LearnerActivity`] to watch live, and its transcript is kept with the run.

use std::fmt::Write;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use caudra_config::{CODE_TOOL_NAME, LearningTarget};
use caudra_providers::ModelPurpose;
use caudra_storage::usage_ledger::LedgerPurpose;
use futures_lite::future;
use serde::de::DeserializeOwned;
use serde_json::Value;
use smol::Timer;
use tracing::warn;

use super::apply::{OUTPUT_SCHEMA, Report};
use super::digest::Digest;
use super::dream::report::OUTPUT_SCHEMA as DREAM_SCHEMA;
use super::targets::{InstructionFile, heading};
use super::{LearnerActivity, LearnerStep};
use crate::AgentMode;
pub use crate::agent::budget::Spend;
use crate::agent::budget::{CallAllowance, Overrun, RunBudget};
use crate::agent::subagent::{TaskIdentity, TaskModel};
use crate::agent::task_runner::{
    SubagentTaskRunner, TaskHostContext, TaskOutcome, TaskRequest, TaskRunner,
};
use crate::cancel::CancelToken;
use crate::subagent_history::{SubagentHistoryStore, SubagentTaskMode};
use crate::tools::{
    FILE_GLOB_TOOL_NAME, FILE_GREP_TOOL_NAME, FILE_INDEX_TOOL_NAME, FILE_READ_TOOL_NAME,
    MEMORY_TOOL_NAME, SOURCE_CODE_CONTEXT_TOOL_NAME, SOURCE_CODE_REFS_TOOL_NAME,
    TOOL_OUTPUT_TOOL_NAME, ToolFilter,
};
use crate::types::{AgentEvent, EventSender};

/// Tool calls one learner run may make besides its file reads.
pub const MAX_TOOL_CALLS: usize = 40;
/// Tokens one run may spend, as [`RunBudget`] counts them, before it is
/// stopped.
pub const MAX_TOKENS: u64 = 300_000;
/// History reads one dream may make.
pub const MAX_HISTORY_READS: usize = 12;
/// `code` snippets one dream may run its reads in.
const MAX_SNIPPETS: usize = 6;
/// File and code reads one learner run may make: its digest spans many
/// sessions, and checking where a few of their files and names live now
/// takes a search and a read or two each.
pub const MAX_LEARN_FILE_READS: usize = 30;
/// File and code reads one dream may make: a search and a read or two for
/// each of the six notes it rereads, and a few more.
pub const MAX_DREAM_FILE_READS: usize = 20;
/// Calls refused past an allowance before the run is stopped and asked for
/// its report.
const MAX_REFUSED_CALLS: usize = 3;
/// The tools a learner or dreamer reads the project with, counted against a
/// file-read allowance of their own so they never spend its history calls.
pub const READ_TOOLS: &[&str] = &[
    FILE_READ_TOOL_NAME,
    FILE_GLOB_TOOL_NAME,
    FILE_GREP_TOOL_NAME,
    FILE_INDEX_TOOL_NAME,
    SOURCE_CODE_CONTEXT_TOOL_NAME,
    SOURCE_CODE_REFS_TOOL_NAME,
    TOOL_OUTPUT_TOOL_NAME,
];
/// What a learner or dreamer may call, each call held to reads: `code` for
/// history, `memory` for the notes, and [`READ_TOOLS`]. Narrower than a side
/// question's [`ASIDE_TOOLS`](crate::agent::aside::ASIDE_TOOLS), since nobody
/// watches these runs: no web tools, because they stay offline and web text
/// is no evidence; no `shell`, because even its reads run commands; no
/// `batch`, because its calls never reach the run's events, so they would
/// escape the file-read allowance; and none of the tools that are no pure
/// read or have no bearing on notes.
pub const BACKGROUND_TOOLS: &[&str] = &[
    CODE_TOOL_NAME,
    MEMORY_TOOL_NAME,
    FILE_READ_TOOL_NAME,
    FILE_GLOB_TOOL_NAME,
    FILE_GREP_TOOL_NAME,
    FILE_INDEX_TOOL_NAME,
    SOURCE_CODE_CONTEXT_TOOL_NAME,
    SOURCE_CODE_REFS_TOOL_NAME,
    TOOL_OUTPUT_TOOL_NAME,
];
/// The final turn may call `structured_output` and retry it once.
const REPORT_BUDGET: RunBudget = RunBudget::new(2, MAX_TOKENS / 4);
/// How long a run may take, its final report turn included.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// The part of [`RUN_TIMEOUT`] kept for the final report turn.
const REPORT_TIME: Duration = Duration::from_secs(3 * 60);
pub const TOO_MANY_CALLS: &str = "the learner made too many tool calls";
pub const TOO_MANY_TOKENS: &str = "the learner spent too many tokens";
pub const TOO_LONG: &str = "the learner ran out of time to read history";
pub const NO_REPORT: &str = "the learner sent no report";
pub const CALLS_SPENT: &str = "This run has used its history calls. Report now through \
`structured_output` from what you have read.";
pub const FILE_READS_SPENT: &str = "This run has used its file and code reads. Report now through \
`structured_output`, or settle the rest from history.";
pub const OUTSIDE_READ_ROOTS: &str = "This run reads only the project, its other checkouts, \
scratch, and the project's plans and notes. Settle this from history or from files inside the \
project.";
const REPORT_CALL_SUFFIX: &str = ":report";
pub const REPORT_NOW: &str = "Your budget for reading history is spent and your tools are gone. \
Report now through `structured_output` only what the references you already read support, and \
leave out anything you did not check. Set `reviewed_through` to the reference of the last digest \
item you finished reviewing, in the digest's order. The next run starts after that item.";
pub const DREAM_REPORT_NOW: &str = "Your budget for reading history is spent and your tools are \
gone. Report now through `structured_output` only the operations the references you already read \
support, and list the notes you could not settle under `unresolved`.";
const PROMPT: &str = include_str!("../prompts/learner.md");
const NO_FILE: &str = "(no such file yet)";
const NO_BLOCK: &str = "(no learned block yet)";

/// What kind of run a child agent makes, and what it may spend.
pub struct Job {
    label: &'static str,
    call_prefix: &'static str,
    purpose: ModelPurpose,
    schema: &'static LazyLock<Value>,
    budget: RunBudget,
    report_now: &'static str,
}

pub const LEARN: Job = Job {
    label: "learner",
    call_prefix: "learn:",
    purpose: ModelPurpose::Learn,
    schema: &OUTPUT_SCHEMA,
    budget: RunBudget::new(MAX_TOOL_CALLS, MAX_TOKENS).with_reads(READ_TOOLS, MAX_LEARN_FILE_READS),
    report_now: REPORT_NOW,
};

pub const DREAM: Job = Job {
    label: "dreamer",
    call_prefix: "dream:",
    purpose: ModelPurpose::Dream,
    schema: &DREAM_SCHEMA,
    budget: RunBudget::counting_host_calls(MAX_HISTORY_READS + MAX_SNIPPETS, MAX_TOKENS / 2)
        .with_reads(READ_TOOLS, MAX_DREAM_FILE_READS),
    report_now: DREAM_REPORT_NOW,
};

/// A session's task host narrowed to what a learner or dreamer may do: the
/// reads of [`BACKGROUND_TOOLS`] only, held to the session's read roots
/// whatever the permission mode or rules allow, no MCP server, no recall or
/// memory nudges, no global notes it could copy into instructions, nobody to
/// ask, history held to this project, and a task history of its own that
/// nothing persists. When its tools run on this machine, it works in `root`,
/// whichever checkout or subdirectory of the project the session is in.
pub fn learner_host(mut host: TaskHostContext, root: &Path) -> TaskHostContext {
    if host.host_cwd.is_none() {
        host.permissions = Arc::new(host.permissions.fork_at(root));
        host.task_environment = host.task_environment.at(root);
    }
    host.config.history_project_only = true;
    host.config.no_memory_recall = true;
    host.config.no_global_memory = true;
    host.config.background_run = true;
    host.config.memory_nudges = false;
    host.call_allowance = allowance();
    host.mcp = None;
    host.answers = None;
    host.subagent_history = SubagentHistoryStore::default();
    host.jobs = None;
    host.plan = None;
    host.mode = Arc::new(|| AgentMode::Build);
    host.tool_ceiling = ToolFilter::reads_among(BACKGROUND_TOOLS, &host.tool_ceiling);
    host
}

/// A fresh allowance for one learner or dreamer turn, its reads held to the
/// read roots.
fn allowance() -> CallAllowance {
    CallAllowance::new(
        CALLS_SPENT,
        READ_TOOLS,
        FILE_READS_SPENT,
        Some(OUTSIDE_READ_ROOTS),
    )
}

/// What the learner is shown besides its instructions.
pub struct Shown<'a> {
    pub digest: &'a Digest,
    pub memory_view: Option<String>,
    pub files: &'a [InstructionFile],
    pub targets: &'a [LearningTarget],
    /// Where skill drafts go and the skills earlier drafts wrote.
    pub skills: Option<String>,
}

/// The task prompt: the instructions, the targets enabled here with each
/// file's block, the memory view, the skills section, and the digest.
pub fn prompt(shown: &Shown<'_>) -> String {
    let mut prompt = format!("{PROMPT}\n## Enabled targets\n\n");
    let enabled: Vec<&str> = shown.targets.iter().map(|target| target.as_str()).collect();
    let _ = writeln!(prompt, "{}\n", enabled.join(", "));
    for file in shown.files {
        let _ = writeln!(
            prompt,
            "### `{}`: {} ({})\n",
            file.target.as_str(),
            heading(file.target).trim_start_matches("## "),
            file.path.display()
        );
        let bullets = file.bullets();
        match (&file.content, bullets.is_empty()) {
            (None, _) => prompt.push_str(NO_FILE),
            (Some(_), true) => prompt.push_str(NO_BLOCK),
            (Some(_), false) => {
                for bullet in bullets {
                    let _ = writeln!(prompt, "- {bullet}");
                }
            }
        }
        prompt.push_str("\n\n");
    }
    if let Some(view) = &shown.memory_view {
        let _ = writeln!(prompt, "## Memory view\n\n{view}\n");
    }
    if let Some(skills) = &shown.skills {
        let _ = writeln!(prompt, "{skills}");
    }
    let _ = write!(
        prompt,
        "## Digest\n\n{} items from {} sessions, oldest first.\n\n{}",
        shown.digest.items, shown.digest.sessions, shown.digest.text
    );
    prompt
}

/// How a run went.
#[derive(Debug)]
pub struct Ran<R = Report> {
    pub report: Result<R, String>,
    pub model: String,
    pub tokens: u64,
    /// The learner's conversation as JSON messages, when the child closed.
    pub transcript: Option<String>,
    /// The cap the learner reached, even when it reported on its own before
    /// the stop took hold.
    pub stopped: Option<&'static str>,
    /// What the run spent before its final report turn, if it needed one.
    pub tally: Tally,
}

/// What a run spent against its caps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// Tokens as [`RunBudget`] counts them, unlike [`Ran::tokens`], which
    /// counts every token billed.
    pub fresh_tokens: u64,
    /// Tool calls besides file reads, each call a `code` snippet made on the
    /// host among them when the job counts those.
    pub calls: usize,
    /// The calls `code` snippets made on the host, such as history reads.
    pub host_calls: usize,
    pub file_reads: usize,
    pub refused: usize,
}

/// The learner's host for its final turn: `structured_output` only.
fn reporting_host(host: &TaskHostContext) -> TaskHostContext {
    let mut host = host.clone();
    host.tool_ceiling = ToolFilter::Only(Vec::new());
    host
}

/// Runs `job` on `host` with `prompt`, stopping it at the first cap it
/// reaches and then asking it once, with no tools and [`REPORT_TIME`] left,
/// for its report.
pub async fn run<R: DeserializeOwned>(
    host: Arc<TaskHostContext>,
    job: &Job,
    run_id: i64,
    prompt: String,
    spend: &Spend,
) -> Ran<R> {
    let call_id = format!("{}{run_id}", job.call_prefix);
    let first = request(job, Some(prompt), TaskIdentity::Derive, call_id.clone());
    let mut watched = Watched::new(spend, run_id, job.budget.clone());
    let (outcome, stopped) = watched
        .run(Arc::clone(&host), first, RUN_TIMEOUT - REPORT_TIME)
        .await;
    let tally = watched.tally();
    let mut tokens = watched.budget.tokens().max(outcome.tokens_used);
    let (outcome, transcript) = match (stopped, outcome.success, &outcome.task_id) {
        (Some(_), false, Some(task_id)) => {
            let last_turn = request(
                job,
                Some(job.report_now.to_owned()),
                TaskIdentity::Continue(task_id.clone()),
                format!("{call_id}{REPORT_CALL_SUFFIX}"),
            );
            let mut reporting = Watched::new(spend, run_id, REPORT_BUDGET);
            let (last, over) = reporting
                .run(Arc::new(reporting_host(&host)), last_turn, REPORT_TIME)
                .await;
            tokens += reporting.budget.tokens().max(last.tokens_used);
            let transcript = reporting.transcript.or(watched.transcript);
            match over {
                None => (last, transcript),
                Some(_) => (outcome, transcript),
            }
        }
        _ => (outcome, watched.transcript),
    };
    let report = match (outcome.success, stopped) {
        (true, _) => serde_json::from_value(outcome.output).map_err(|error| error.to_string()),
        (false, Some(reason)) => Err(reason.to_owned()),
        (false, None) => Err(outcome.error.unwrap_or_else(|| NO_REPORT.to_owned())),
    };
    Ran {
        report,
        model: outcome.model.unwrap_or_default(),
        tokens,
        transcript,
        stopped,
        tally,
    }
}

fn request(job: &Job, prompt: Option<String>, task: TaskIdentity, call_id: String) -> TaskRequest {
    TaskRequest {
        prompt,
        label: job.label.to_owned(),
        task,
        mode: Some(SubagentTaskMode::Plan),
        profile: None,
        model: TaskModel {
            job: Some(job.purpose),
            ..TaskModel::default()
        },
        output_schema: Some(Value::clone(job.schema)),
        call_id,
    }
}

/// What a run has done so far: its spend and calls against the caps, and its
/// conversation once the child hands it back. Everything else it does goes
/// on to the frontends as [`LearnerActivity`].
struct Watched<'a> {
    spend: &'a Spend,
    run_id: i64,
    budget: RunBudget,
    allowance: CallAllowance,
    transcript: Option<String>,
}

impl<'a> Watched<'a> {
    fn new(spend: &'a Spend, run_id: i64, budget: RunBudget) -> Self {
        Self {
            spend,
            run_id,
            budget,
            allowance: allowance(),
            transcript: None,
        }
    }

    fn tally(&self) -> Tally {
        Tally {
            fresh_tokens: self.budget.tokens(),
            calls: self.budget.calls(),
            host_calls: self.budget.host_calls(),
            file_reads: self.budget.read_calls(),
            refused: self.allowance.refused(),
        }
    }

    /// Runs `request` on `host` until it ends, goes past the budget, or
    /// takes longer than `time`, and says which cap stopped it.
    async fn run(
        &mut self,
        host: Arc<TaskHostContext>,
        request: TaskRequest,
        time: Duration,
    ) -> (TaskOutcome, Option<&'static str>) {
        let (events_tx, events_rx) = flume::unbounded();
        let (trigger, cancel) = CancelToken::new();
        let runner = SubagentTaskRunner::new(Arc::new(TaskHostContext {
            call_allowance: self.allowance.clone(),
            ..TaskHostContext::clone(&host)
        }));
        let task = runner.run(request, cancel, EventSender::new(events_tx, 0));
        let mut stopped = None;
        let mut trigger = Some(trigger);
        let outcome = {
            let watch = async {
                let mut timer = Timer::after(time);
                loop {
                    let next =
                        future::or(async { Some(events_rx.recv_async().await.ok()) }, async {
                            (&mut timer).await;
                            None
                        })
                        .await;
                    let reason = match next {
                        Some(Some(envelope)) => {
                            self.take(envelope.event).await;
                            self.over()
                        }
                        Some(None) => break,
                        None => {
                            timer = Timer::never();
                            Some(TOO_LONG)
                        }
                    };
                    if let Some(reason) = reason
                        && let Some(trigger) = trigger.take()
                    {
                        stopped = Some(reason);
                        trigger.cancel();
                    }
                }
                future::pending().await
            };
            future::or(task, watch).await
        };
        while let Ok(envelope) = events_rx.try_recv() {
            self.take(envelope.event).await;
        }
        (outcome, stopped.or_else(|| self.over()))
    }

    async fn take(&mut self, event: AgentEvent) {
        self.budget.observe(&event);
        if self.budget.calls_spent() {
            self.allowance.spend();
        }
        if self.budget.reads_spent() {
            self.allowance.spend_reads();
        }
        match &event {
            AgentEvent::SubagentHistory { messages, .. } => {
                self.transcript = serde_json::to_string(messages)
                    .inspect_err(
                        |error| warn!(%error, run = self.run_id, "learner transcript not kept"),
                    )
                    .ok();
                return;
            }
            AgentEvent::TurnComplete(turn) => {
                self.spend.report(turn, LedgerPurpose::Learning).await;
            }
            _ => {}
        }
        self.spend
            .events
            .try_send(AgentEvent::LearnerActivity(Box::new(LearnerActivity {
                run_id: self.run_id,
                step: LearnerStep::Event(Box::new(event)),
            })));
    }

    /// The cap that stops the run: calls it went on making once refused,
    /// calls that got past the refusal, or its tokens.
    fn over(&self) -> Option<&'static str> {
        if self.allowance.refused() > MAX_REFUSED_CALLS {
            return Some(TOO_MANY_CALLS);
        }
        self.budget.overrun().map(|overrun| match overrun {
            Overrun::ToolCalls => TOO_MANY_CALLS,
            Overrun::Tokens => TOO_MANY_TOKENS,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use caudra_config::{DefaultEffect, FeatureFlags, PermissionsConfig};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::cancel::CancelMap;
    use crate::history::HistoryProject;
    use crate::learning::targets::canonical_root;
    use crate::permissions::PermissionManager;
    use crate::prompt::CHECKOUT_SLOT;
    use crate::tools::native::memory::{GLOBAL_WITHHELD, MemoryTool};
    use crate::tools::registry::{Tool, ToolRegistry};
    use crate::tools::test_support::stub_ctx;
    use crate::tools::{
        BATCH_TOOL_NAME, FILE_APPLY_PATCH_TOOL_NAME, FILE_EDIT_TOOL_NAME, FILE_WRITE_TOOL_NAME,
        FileReadTracker, READ_ONLY_TOOL_RESTRICTED, SHELL_TOOL_NAME, TASK_TOOL_NAME, ToolContext,
        WEBFETCH_TOOL_NAME, WEBSEARCH_TOOL_NAME, native, standalone_tool_ctx,
    };
    use crate::types::ToolDoneEvent;
    use crate::worktree::git::fixture::{Repository, git};

    const CALL_ID: &str = "learn:1";
    const PROJECT: &str = "/tmp";
    const NOTE: &str = "note.md";
    const SUBDIR: &str = "docs";
    const LINKED: &str = "linked";
    const CWD_SLOT: &str = "{cwd}";

    fn host_of(base: &ToolContext) -> TaskHostContext {
        let (provider, model) = (Arc::clone(&base.provider), Arc::clone(&base.model));
        let root = canonical_root(&base.permissions.project_cwd());
        learner_host(
            TaskHostContext::from_tool_context(
                base,
                Arc::new(move || (Arc::clone(&provider), Arc::clone(&model))),
                Arc::new(|| AgentMode::Build),
                Arc::new(CancelMap::new()),
            ),
            &root,
        )
    }

    /// A session working in `cwd`.
    fn session_at(cwd: &Path) -> ToolContext {
        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            cwd.to_path_buf(),
            Arc::default(),
        ));
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.permissions = permissions;
        ctx.task_environment = ctx.task_environment.at(cwd);
        ctx
    }

    /// The context a learner's or dreamer's launched agent dispatches in,
    /// over the native tools, its filter narrowed by the host's ceiling as
    /// the launched agent narrows it.
    fn background_ctx() -> (ToolContext, Arc<ToolRegistry>, CallAllowance) {
        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig {
                default: DefaultEffect::Allow,
                rules: vec![],
                ..Default::default()
            },
            PathBuf::from(PROJECT),
            Arc::default(),
        ));
        let registry = Arc::new(ToolRegistry::new());
        native::register(&registry, FeatureFlags::default()).unwrap();
        let base = standalone_tool_ctx(
            &AgentMode::Build,
            &EventSender::new(flume::unbounded().0, 0),
            CancelToken::none(),
            permissions,
            FileReadTracker::fresh(),
            None,
            Arc::clone(&registry),
        );
        let host = host_of(&base);
        let allowance = host.call_allowance.clone();
        let mut ctx = host.chat_context(
            CancelToken::none(),
            EventSender::new(flume::unbounded().0, 0),
            CALL_ID,
        );
        ctx.tool_filter =
            ToolFilter::from_config(&ctx.config, &ctx.model, &[]).intersect(&host.tool_ceiling);
        (ctx, registry, allowance)
    }

    fn dispatch(
        ctx: &ToolContext,
        registry: &ToolRegistry,
        tool: &str,
        input: Value,
    ) -> ToolDoneEvent {
        smol::block_on(tool_dispatch::run(
            registry,
            None,
            CALL_ID.to_owned(),
            tool,
            &input,
            ctx,
            Emit::Silent,
        ))
    }

    #[test_case(|repository| repository.root.clone() ; "the_main_checkout")]
    #[test_case(|repository| repository.root.join(SUBDIR) ; "a_subdirectory")]
    #[test_case(|repository| repository.sibling(LINKED) ; "a_linked_worktree")]
    #[test_case(|repository| repository.sibling(LINKED).join(SUBDIR) ; "a_subdirectory_of_a_linked_worktree")]
    fn a_run_works_in_the_main_checkout(session: fn(&Repository) -> PathBuf) {
        let repository = Repository::new();
        fs::create_dir(repository.root.join(SUBDIR)).unwrap();
        fs::write(repository.root.join(SUBDIR).join(NOTE), NOTE).unwrap();
        git(&repository.root, &["add", SUBDIR]);
        git(&repository.root, &["commit", "--quiet", "--message", NOTE]);
        let linked = repository.sibling(LINKED).display().to_string();
        git(
            &repository.root,
            &["worktree", "add", "--quiet", "-b", LINKED, &linked],
        );

        let cwd = session(&repository);

        let host = host_of(&session_at(&cwd));

        assert_eq!(
            HistoryProject::local(&cwd).label,
            repository.root.display().to_string()
        );
        assert_eq!(host.permissions.project_cwd(), repository.root);
        assert_eq!(
            host.permissions.read_roots().project_root(),
            repository.root
        );
        assert_eq!(
            host.task_environment.apply(CWD_SLOT),
            repository.root.display().to_string()
        );
        assert_eq!(host.task_environment.apply(CHECKOUT_SLOT), "");
        assert!(host.config.background_run);
    }

    #[test]
    fn background_runs_get_the_read_tools_held_to_reads() {
        let ceiling = host_of(&stub_ctx(&AgentMode::Build)).tool_ceiling;

        assert!(ceiling.admits_only_reads());
        assert!(BACKGROUND_TOOLS.iter().all(|tool| ceiling.matches(tool)));
        assert!(
            READ_TOOLS
                .iter()
                .all(|tool| BACKGROUND_TOOLS.contains(tool))
        );
    }

    #[test_case(FILE_WRITE_TOOL_NAME ; "file_write")]
    #[test_case(FILE_EDIT_TOOL_NAME ; "file_edit")]
    #[test_case(FILE_APPLY_PATCH_TOOL_NAME ; "file_apply_patch")]
    #[test_case(SHELL_TOOL_NAME ; "shell")]
    #[test_case(WEBSEARCH_TOOL_NAME ; "websearch")]
    #[test_case(WEBFETCH_TOOL_NAME ; "webfetch")]
    #[test_case(BATCH_TOOL_NAME ; "batch")]
    #[test_case(TASK_TOOL_NAME ; "task")]
    fn background_runs_never_get_a_tool_that_writes_or_leaves(tool: &str) {
        let (ctx, registry, _) = background_ctx();

        let done = dispatch(&ctx, &registry, tool, json!({}));

        assert!(done.is_error);
        assert!(!ctx.tool_filter.matches(tool));
    }

    #[test]
    fn a_write_through_a_read_tool_is_refused() {
        let (ctx, registry, _) = background_ctx();

        let done = dispatch(
            &ctx,
            &registry,
            MEMORY_TOOL_NAME,
            json!({"command": "write", "path": NOTE, "content": NOTE}),
        );

        assert!(done.is_error);
        let refused = done.output.as_text();
        assert!(refused.contains(READ_ONLY_TOOL_RESTRICTED), "{refused}");
    }

    #[test]
    fn file_reads_past_their_allowance_leave_history_calls() {
        let (ctx, registry, allowance) = background_ctx();
        allowance.spend_reads();

        let done = dispatch(
            &ctx,
            &registry,
            FILE_READ_TOOL_NAME,
            json!({"filePath": NOTE}),
        );

        assert!(done.is_error);
        assert_eq!(done.output.as_text(), FILE_READS_SPENT);
        assert_eq!(allowance.refusal(CODE_TOOL_NAME), None);
    }

    #[test]
    fn history_calls_past_their_allowance_leave_file_reads() {
        let (ctx, registry, allowance) = background_ctx();
        allowance.spend();

        let done = dispatch(
            &ctx,
            &registry,
            MEMORY_TOOL_NAME,
            json!({"command": "view"}),
        );

        assert_eq!(done.output.as_text(), CALLS_SPENT);
        assert_eq!(allowance.refusal(FILE_READ_TOOL_NAME), None);
    }

    #[test_case(json!({ "command": "view", "scope": "global" }) ; "view")]
    #[test_case(json!({ "command": "read", "path": "note.md", "scope": "global" }) ; "read")]
    fn a_learner_reads_no_global_note(input: Value) {
        let host = host_of(&stub_ctx(&AgentMode::Build));
        let ctx = host.chat_context(
            CancelToken::none(),
            EventSender::new(flume::unbounded().0, 0),
            CALL_ID,
        );
        let call = MemoryTool.parse(&input).unwrap();

        let result = smol::block_on(call.execute(&ctx));

        assert!(result.is_error);
        let refused = result.output.unwrap_err();
        assert!(refused.contains(GLOBAL_WITHHELD), "{refused}");
    }
}
