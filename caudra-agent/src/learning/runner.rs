//! One learner or dreamer run: a headless, read-only child agent on its
//! model job that reads what it is shown, corroborates it through `history`
//! in `code`, and reports through `structured_output`. A run that reaches its budget is stopped and
//! asked once more, with no tools left, for the report it can support so far.
//! Its conversation never reaches the session:
//! its history lives in memory only, its events reach the frontends only as
//! [`LearnerActivity`] to watch live, and its transcript is kept with the run.

use std::fmt::Write;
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
use crate::agent::budget::{Overrun, RunBudget};
use crate::agent::subagent::{TaskIdentity, TaskModel};
use crate::agent::task_runner::{
    SubagentTaskRunner, TaskHostContext, TaskOutcome, TaskRequest, TaskRunner,
};
use crate::cancel::CancelToken;
use crate::subagent_history::{SubagentHistoryStore, SubagentTaskMode};
use crate::tools::{MEMORY_TOOL_NAME, ToolFilter};
use crate::types::{AgentEvent, EventSender};

/// Tool calls one run may make before it is stopped.
pub const MAX_TOOL_CALLS: usize = 40;
/// Tokens one run may spend, as [`RunBudget`] counts them, before it is
/// stopped.
pub const MAX_TOKENS: u64 = 300_000;
/// History reads one dream may make.
pub const MAX_HISTORY_READS: usize = 12;
/// `code` snippets one dream may run its reads in.
const MAX_SNIPPETS: usize = 6;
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
    budget: RunBudget::new(MAX_TOOL_CALLS, MAX_TOKENS),
    report_now: REPORT_NOW,
};

pub const DREAM: Job = Job {
    label: "dreamer",
    call_prefix: "dream:",
    purpose: ModelPurpose::Dream,
    schema: &DREAM_SCHEMA,
    budget: RunBudget::counting_host_calls(MAX_HISTORY_READS + MAX_SNIPPETS, MAX_TOKENS / 2),
    report_now: DREAM_REPORT_NOW,
};

/// A session's task host narrowed to what a learner may do: `code` and
/// `memory` only, no recall or memory nudges, no global notes it could copy
/// into instructions, nobody to ask, history held to this project, and a task
/// history of its own that nothing persists.
pub fn learner_host(mut host: TaskHostContext) -> TaskHostContext {
    host.config.history_project_only = true;
    host.config.no_memory_recall = true;
    host.config.no_global_memory = true;
    host.config.memory_nudges = false;
    host.answers = None;
    host.subagent_history = SubagentHistoryStore::default();
    host.jobs = None;
    host.plan = None;
    host.mode = Arc::new(|| AgentMode::Build);
    host.tool_ceiling =
        ToolFilter::Only(vec![CODE_TOOL_NAME.to_owned(), MEMORY_TOOL_NAME.to_owned()])
            .intersect(&host.tool_ceiling);
    host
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
    transcript: Option<String>,
}

impl<'a> Watched<'a> {
    fn new(spend: &'a Spend, run_id: i64, budget: RunBudget) -> Self {
        Self {
            spend,
            run_id,
            budget,
            transcript: None,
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
        let runner = SubagentTaskRunner::new(host);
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

    fn over(&self) -> Option<&'static str> {
        self.budget.overrun().map(|overrun| match overrun {
            Overrun::ToolCalls => TOO_MANY_CALLS,
            Overrun::Tokens => TOO_MANY_TOKENS,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::cancel::CancelMap;
    use crate::tools::native::memory::{GLOBAL_WITHHELD, MemoryTool};
    use crate::tools::registry::Tool;
    use crate::tools::test_support::stub_ctx;

    const CALL_ID: &str = "learn:1";

    #[test_case(json!({ "command": "view", "scope": "global" }) ; "view")]
    #[test_case(json!({ "command": "read", "path": "note.md", "scope": "global" }) ; "read")]
    fn a_learner_reads_no_global_note(input: Value) {
        let base = stub_ctx(&AgentMode::Build);
        let (provider, model) = (Arc::clone(&base.provider), Arc::clone(&base.model));
        let host = learner_host(TaskHostContext::from_tool_context(
            &base,
            Arc::new(move || (Arc::clone(&provider), Arc::clone(&model))),
            Arc::new(|| AgentMode::Build),
            Arc::new(CancelMap::new()),
        ));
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
