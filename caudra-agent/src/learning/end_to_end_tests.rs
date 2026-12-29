//! One learner run from a forced wake to its applied report, with a scripted
//! provider in place of the model and a runner that makes the `history.search`
//! call a snippet would. It runs in a child process whose XDG directories are
//! its own, because `history` resolves the process's state directory.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use caudra_config::{CODE_TOOL_NAME, LearningTarget, PermissionsConfig};
use caudra_providers::provider::{BoxFuture, Provider};
use caudra_providers::{
    AgentError, CacheKey, ContentBlock, Message, Model, ModelInfo, ProviderEvent, RequestOptions,
    Role, StopReason, StreamResponse, TokenUsage,
};
use caudra_storage::history_search::{HistoryQuery, HistoryRef, HistoryScope, TimelineItem};
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::learning::{DREAM, FinishedRun, LEARN, LearningRun, LearningStore, Proposal};
use caudra_storage::memory_journal::EntryOrigin;
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::usage_ledger::{LedgerPurpose, UsageLedger};
use caudra_storage::{StateDir, try_exclusive_state_lock};
use flume::Receiver;
use serde_json::{Map, Value, json};
use tempfile::TempDir;

use super::apply::{Reverted, RunCounts};
use super::digest::KINDS;
use super::dream::worklist::MAX_NOTES;
use super::dream::{self, Place};
use super::problem;
use super::pump::{
    DEFERRED, FAILED, INDEX_BEHIND, LEARNED, NOTHING_SALIENT, NOTHING_TO_DREAM, PARTIAL, SKIPPED,
};
use super::runner::{LOOK_UP_FIRST, MAX_TOKENS, REPORT_NOW, SpendFiler};
use super::skills::{SKILL_SESSIONS, SKILL_TARGET};
use super::targets::{BLOCK_OPEN, bullets};
use super::{LearnedNotice, Learner, LearnerActivity, LearnerDeps, LearnerHandle, LearnerStep};
use crate::AgentMode;
use crate::agent::subagent::STRUCTURED_OUTPUT_TOOL;
use crate::agent::task_runner::{ModelResolver, TaskHostContext};
use crate::cancel::CancelMap;
use crate::code::names::HISTORY_MODULE;
use crate::code::runner::{
    RunFuture, ScriptCall, ScriptInvocation, ScriptOutcome, ScriptOutput, ScriptReply, ScriptRun,
    ScriptRunner, ScriptStatus, install,
};
use crate::decisions::Decisions;
use crate::decisions::learning_salience::tests::routine_decisions;
use crate::history::HistoryProject;
use crate::history::tests::{INDEXER_LOCK_FILE, save, seed, seeded_text, stamped};
use crate::memory::compactor::Ledger;
use crate::memory::store::{MemoryStore, now_ms};
use crate::permissions::{PermissionManager, PermissionMode};
use crate::session::control::LearnerControl;
use crate::spaces::tests::space;
use crate::tools::native::skill::{SKILL_FILE, project_skill_dir};
use crate::tools::test_support::stub_ctx_with_permissions;
use crate::tools::{MEMORY_TOOL_NAME, native};
use crate::types::{AgentEvent, Envelope, EventSender};
use crate::worktree::git::Git;
use crate::worktree::git::fixture::git;

const ISOLATED_ENV: &str = "CAUDRA_LEARNING_E2E_CHILD";
const TEST_PREFIX: &str = "learning::end_to_end_tests::";
const XDG_DIRS: [&str; 4] = [
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
];
const QUERY: &str = "nextest";
const SEARCH_METHOD: &str = "search";
const SNIPPET: &str = "history.search(\"nextest\")";
const RULE: &str = "Run tests with cargo nextest, never cargo test";
const NOTE: &str = "testing.md";
const NOTE_BODY: &str = "# Testing\n\ncargo nextest is the test runner here.";
const SUMMARY: &str = "learned the zephyrine test runner";
const LEARNER_ONLY_WORD: &str = "zephyrine";
const HAND_WRITTEN: &str = "# Project\n";
const INSTRUCTION_FILE: &str = "AGENTS.md";
const HOUR_MS: u64 = 3_600_000;
const TIMELINE_LIMIT: usize = 64;
const RUN_WAIT: Duration = Duration::from_secs(60);
const STARTED: &str = "started";
const TOOL_STARTED: &str = "tool started";
const INDEX_BUDGET: Duration = Duration::from_secs(5);
const SEEDED_MESSAGES: usize = 4;
const SEEDED_SESSIONS: usize = 2;
const UNINDEXED: &str = "the quokka build needs two passes";
const LOCK_FILE_MODE: u32 = 0o600;
const TURN: TokenUsage = TokenUsage {
    input: 100,
    output: 20,
    cache_creation: 0,
    cache_read: 0,
    reasoning: 0,
};

/// What the learner's model answers: `responses` in order, and `report_turn` in order once
/// it was asked for its report after its budget ran out.
#[derive(Default)]
struct Script {
    responses: Vec<StreamResponse>,
    report_turn: Vec<StreamResponse>,
}

/// Answers each request with the next scripted response, keeping what it was sent.
struct ScriptedProvider {
    script: Mutex<Script>,
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
}

/// Whether `messages` hold the request for a report that ends a run past its budget.
fn asks_for_report(messages: &[Message]) -> bool {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .any(|block| matches!(block, ContentBlock::Text { text } if text.contains(REPORT_NOW)))
}

impl Provider for ScriptedProvider {
    fn stream_message<'a>(
        &'a self,
        _: &'a Model,
        messages: &'a [Message],
        _: &'a str,
        _: &'a Value,
        _: &'a flume::Sender<ProviderEvent>,
        _: RequestOptions,
        _: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(messages.to_vec());
            let mut script = self.script.lock().unwrap();
            let responses = match asks_for_report(messages) {
                true => &mut script.report_turn,
                false => &mut script.responses,
            };
            match responses.is_empty() {
                true => Err(AgentError::Config {
                    message: "script exhausted".into(),
                }),
                false => Ok(responses.remove(0)),
            }
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

/// Runs any snippet as one `history.search(QUERY)`, asking again when the first call raises with
/// the module's reference, and returns what the search answered.
struct HistoryRunner;

impl ScriptRunner for HistoryRunner {
    fn run(&self, run: ScriptRun) -> RunFuture {
        Box::pin(async move {
            let search = || ScriptCall {
                namespace: Some(HISTORY_MODULE.to_owned()),
                name: SEARCH_METHOD.to_owned(),
                args: vec![Value::from(QUERY)],
                kwargs: Map::new(),
                timeout: None,
                key: None,
            };
            let reply = match answer(run.host.call(search())).await {
                Ok(found) => Ok(found),
                Err(_) => answer(run.host.call(search())).await,
            };
            ScriptOutcome {
                output: Some(ScriptOutput {
                    result: reply.unwrap_or_else(|error| Value::from(error.message)),
                    diagnostic: None,
                    ..ScriptOutput::refused(ScriptStatus::Completed, String::new())
                }),
                ..ScriptOutcome::default()
            }
        })
    }
}

async fn answer(invocation: ScriptInvocation) -> ScriptReply {
    invocation.reply().await
}

fn response(content: Vec<ContentBlock>, stop: StopReason) -> StreamResponse {
    StreamResponse {
        message: Message {
            role: Role::Assistant,
            content,
            ..Default::default()
        },
        usage: TURN,
        stop_reason: Some(stop),
        ..Default::default()
    }
}

/// The learner's script: one `code` call that searches history, then its report citing an item
/// from each of the two sessions, then an empty close.
fn script(evidence: &[String]) -> Script {
    let report = json!({
        "memory": [{"name": NOTE, "content": NOTE_BODY, "evidence": evidence}],
        "instructions": {"project": {"bullets": [{"text": RULE, "evidence": evidence}]}},
        "summary": SUMMARY,
    });
    let mut responses = vec![response(
        vec![ContentBlock::tool_use(
            "c1",
            CODE_TOOL_NAME,
            json!({"code": SNIPPET}),
        )],
        StopReason::ToolUse,
    )];
    responses.extend(reported(report));
    Script {
        responses,
        ..Script::default()
    }
}

/// `report` through `structured_output`, then an empty close.
fn reported(report: Value) -> [StreamResponse; 2] {
    [
        response(
            vec![ContentBlock::tool_use("r1", STRUCTURED_OUTPUT_TOOL, report)],
            StopReason::ToolUse,
        ),
        response(
            vec![ContentBlock::Text {
                text: String::new(),
            }],
            StopReason::EndTurn,
        ),
    ]
}

/// Re-runs `test` in a child whose home and XDG directories are `home`.
fn run_isolated(test: &str, home: &Path) {
    let mut command = Command::new(env::current_exe().unwrap());
    command
        .args(["--exact", &format!("{TEST_PREFIX}{test}"), "--nocapture"])
        .env_clear()
        .env(ISOLATED_ENV, "1")
        .env("HOME", home)
        .current_dir(home);
    for name in XDG_DIRS {
        command.env(name, home);
    }
    assert!(command.status().unwrap().success());
}

/// `count` saved sessions of `project`, an hour old, each with two typed messages about `QUERY`.
fn seed_sessions(state: &StateDir, project: &str, count: usize) -> Vec<SessionId> {
    let base = u64::try_from(now_ms()).unwrap() - HOUR_MS;
    (0..count)
        .map(|session| {
            let items: Vec<(u64, String)> = (0..2)
                .map(|message| {
                    let index = session * 2 + message;
                    (stamped(base, index), seeded_text(QUERY, index))
                })
                .collect();
            seed(state.path(), project, &items)
        })
        .collect()
}

/// The project's history, oldest first.
fn timeline(state: &StateDir, project: &Path) -> Vec<TimelineItem> {
    let database = SessionDatabase::open_state(state).unwrap();
    let scope = HistoryScope::Project(HistoryProject::local(project).scope);
    database
        .history_timeline(
            &scope,
            &KINDS,
            0,
            u64::try_from(now_ms()).unwrap(),
            TIMELINE_LIMIT,
        )
        .unwrap()
}

/// One reference into each seeded session, as the learner would cite them.
fn evidence(state: &StateDir, project: &Path) -> Vec<String> {
    let mut cited: Vec<String> = Vec::new();
    let mut sessions = Vec::new();
    for item in timeline(state, project) {
        if !sessions.contains(&item.reference.session) {
            sessions.push(item.reference.session);
            cited.push(item.reference.to_string());
        }
    }
    cited
}

fn hits(state: &StateDir, text: &str) -> usize {
    let database = SessionDatabase::open_state(state).unwrap();
    database
        .catch_up_history(&HistoryScope::All, Instant::now() + INDEX_BUDGET)
        .unwrap();
    database
        .search_history(&HistoryQuery::new(text, HistoryScope::All))
        .unwrap()
        .hits
        .len()
}

/// What the learner's `code` call answered, as its tool result.
fn code_results(requests: &[Vec<Message>]) -> String {
    requests
        .iter()
        .flatten()
        .flat_map(|message| &message.content)
        .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
        .map(|block| serde_json::to_string(block).unwrap())
        .collect()
}

/// A project with two seeded sessions and a learner whose model answers from a script.
struct Fixture {
    state: StateDir,
    project: PathBuf,
    cited: Vec<String>,
    memory: Arc<MemoryStore>,
    learner: Learner,
    events: Receiver<Envelope>,
    requests: Arc<Mutex<Vec<Vec<Message>>>>,
    _dirs: [TempDir; 2],
}

impl Fixture {
    /// The learner's model answers `script(cited)`, and `decisions` is the session's engine.
    fn new(script: fn(&[String]) -> Script, decisions: Option<Decisions>) -> Self {
        Self::seeded(script, decisions, SEEDED_SESSIONS)
    }

    /// As [`Fixture::new`], with `sessions` seeded sessions.
    fn seeded(
        script: fn(&[String]) -> Script,
        decisions: Option<Decisions>,
        sessions: usize,
    ) -> Self {
        install(Arc::new(HistoryRunner));
        let home = env::var_os("HOME").unwrap();
        let project_dir = TempDir::new_in(&home).unwrap();
        let config_dir = TempDir::new_in(&home).unwrap();
        let project = canonicalize_clean(project_dir.path());
        let project_text = project.display().to_string();
        fs::write(project.join(INSTRUCTION_FILE), HAND_WRITTEN).unwrap();
        let state = StateDir::resolve().unwrap();
        let sessions = seed_sessions(&state, &project_text, sessions);
        let cited = evidence(&state, &project);
        assert_eq!(cited.len(), sessions.len());

        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            project.clone(),
            Arc::default(),
        ));
        permissions.set_session_mode(Some(PermissionMode::Yolo));
        permissions.set_decisions(decisions);
        let mut ctx = stub_ctx_with_permissions(&AgentMode::Build, permissions);
        let requests = Arc::default();
        ctx.provider = Arc::new(ScriptedProvider {
            script: Mutex::new(script(&cited)),
            requests: Arc::clone(&requests),
        });
        ctx.session_id = Some(SessionRef::from_id(sessions[0]));
        native::register(&ctx.registry).unwrap();
        let model: ModelResolver = Arc::new({
            let (provider, model) = (Arc::clone(&ctx.provider), Arc::clone(&ctx.model));
            move || (Arc::clone(&provider), Arc::clone(&model))
        });
        let host = TaskHostContext::from_tool_context(
            &ctx,
            model,
            Arc::new(|| AgentMode::Build),
            Arc::new(CancelMap::new()),
        );
        let memory = MemoryStore::for_cwd(&state, &project).unwrap();
        let (events_tx, events) = flume::unbounded();
        let learner = Learner::start(LearnerDeps {
            state: state.clone(),
            cwd: project.clone(),
            config_dir: Some(config_dir.path().to_path_buf()),
            host,
            memory: Some(Arc::clone(&memory)),
            targets: vec![LearningTarget::Project, LearningTarget::Memory],
            spend: SpendFiler {
                events: EventSender::new(events_tx, 0),
                ledger: Some(Ledger {
                    state: state.clone(),
                    cwd: project_text,
                }),
            },
        });
        Self {
            state,
            project,
            cited,
            memory,
            learner,
            events,
            requests,
            _dirs: [project_dir, config_dir],
        }
    }

    /// Forces a run and returns the run row once it finished, with the purposes its spend was
    /// filed under.
    fn run(&self) -> (LearningRun, Vec<LedgerPurpose>) {
        assert!(self.learner.handle().run_now());
        let mut usage = Vec::new();
        loop {
            match self.events.recv_timeout(RUN_WAIT).unwrap().event {
                AgentEvent::ModelUsage { purpose, .. } => usage.push(purpose),
                AgentEvent::LearnerActivity(activity)
                    if matches!(activity.step, LearnerStep::Finished { .. }) =>
                {
                    break;
                }
                _ => {}
            }
        }
        (self.last_run(), usage)
    }

    fn last_run(&self) -> LearningRun {
        LearningStore::open(&self.state)
            .unwrap()
            .runs(self.learner.handle().project(), 1)
            .unwrap()
            .remove(0)
    }

    fn cursor(&self) -> i64 {
        LearningStore::open(&self.state)
            .unwrap()
            .project(self.learner.handle().project())
            .unwrap()
            .unwrap()
            .through_ms
    }
}

/// A forced run reads two sessions through `history.search`, reports, and lands the report:
/// the project block, a memory note journaled as the run's, a `Learned` event, its spend under
/// `learning`, and an advanced cursor, while its own conversation stays out of history.
#[test]
fn a_forced_run_learns_from_two_sessions() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_forced_run_learns_from_two_sessions",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(script, None);
    let Fixture {
        state,
        project,
        cited,
        memory,
        learner,
        events,
        requests,
        ..
    } = &fixture;

    assert!(learner.handle().run_now());
    let mut usage = Vec::new();
    let mut watched = Vec::new();
    let notice: LearnedNotice = loop {
        match events.recv_timeout(RUN_WAIT).unwrap().event {
            AgentEvent::Learned(notice) => break *notice,
            AgentEvent::ModelUsage { purpose, .. } => usage.push(purpose),
            AgentEvent::LearnerActivity(activity) => {
                let LearnerActivity { run_id, step } = *activity;
                let step = match step {
                    LearnerStep::Started { .. } => STARTED.to_owned(),
                    LearnerStep::Event(event) if matches!(*event, AgentEvent::ToolStart(_)) => {
                        TOOL_STARTED.to_owned()
                    }
                    LearnerStep::Event(_) => continue,
                    LearnerStep::Finished { outcome } => outcome,
                };
                watched.push((run_id, step));
            }
            _ => {}
        }
    };

    let store = LearningStore::open(state).unwrap();
    let run = fixture.last_run();
    assert_eq!(run.outcome, LEARNED, "{}", run.summary);
    assert_eq!(
        (notice.run_id, notice.project, notice.notes),
        (run.id, 1, 1)
    );
    assert_eq!(notice.summary, SUMMARY);
    let counts: RunCounts = serde_json::from_str(&run.counts).unwrap();
    assert_eq!((counts.proposed, counts.applied), (2, 2), "{}", run.counts);
    assert!(watched.iter().all(|(run_id, _)| *run_id == run.id));
    let steps: Vec<&str> = watched.iter().map(|(_, step)| step.as_str()).collect();
    assert_eq!(steps.first(), Some(&STARTED), "{steps:?}");
    assert!(steps.contains(&TOOL_STARTED), "{steps:?}");
    assert_eq!(steps.last(), Some(&LEARNED), "{steps:?}");
    let transcript = store.transcript(run.id).unwrap().unwrap_or_default();
    assert!(transcript.contains(LEARNER_ONLY_WORD), "{transcript}");
    let searched = code_results(&requests.lock().unwrap());
    assert!(
        cited.iter().all(|cited| searched.contains(cited)),
        "{searched}"
    );

    let written = fs::read_to_string(project.join(INSTRUCTION_FILE)).unwrap();
    assert!(written.starts_with(HAND_WRITTEN) && written.contains(BLOCK_OPEN));
    assert_eq!(bullets(&written), vec![RULE.to_owned()]);
    let entries = memory.journal().current(memory.scope()).unwrap();
    assert_eq!(entries[0].meta.origin, EntryOrigin::Learner(run.id));

    assert!(!usage.is_empty());
    assert!(
        usage
            .iter()
            .all(|purpose| *purpose == LedgerPurpose::Learning)
    );
    let ledger = UsageLedger::open(state).unwrap().buckets(None).unwrap();
    assert!(!ledger.is_empty());
    assert!(
        ledger
            .iter()
            .all(|bucket| bucket.purpose == LedgerPurpose::Learning.storage_name())
    );

    let cursor = fixture.cursor();
    assert!(cursor > 0);
    assert_eq!(cursor, run.through_ms);
    assert_eq!(hits(state, LEARNER_ONLY_WORD), 0);
    assert!(hits(state, QUERY) > 0);
}

/// The learner's first request spends past the token cap, then its final turn reports a note
/// citing only the first session and names the first item as the last one it reviewed.
fn over_budget(evidence: &[String]) -> Script {
    let mut script = over_budget_silent(evidence);
    script.report_turn = reported(json!({
        "memory": [{"name": NOTE, "content": NOTE_BODY, "evidence": &evidence[..1]}],
        "summary": SUMMARY,
        "reviewed_through": evidence[0],
    }))
    .into();
    script
}

/// As [`over_budget`], with a report that names no reviewed item.
fn over_budget_silent(evidence: &[String]) -> Script {
    let report = json!({
        "memory": [{"name": NOTE, "content": NOTE_BODY, "evidence": &evidence[..1]}],
        "summary": SUMMARY,
    });
    let mut spent = response(
        vec![ContentBlock::tool_use(
            "m1",
            MEMORY_TOOL_NAME,
            json!({"command": "view"}),
        )],
        StopReason::ToolUse,
    );
    spent.usage.output = MAX_TOKENS + 1;
    Script {
        responses: vec![spent],
        report_turn: reported(report).into(),
    }
}

/// A learner stopped at its budget is asked once more for its report, with no tools: what it
/// reports lands, and the cursor moves past the item it says it reviewed last, not to the end.
#[test]
fn a_run_stopped_at_its_budget_still_reports() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_run_stopped_at_its_budget_still_reports",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(over_budget, None);

    let (cursor, newest) = stopped_at_budget(&fixture);

    assert!(cursor > 0 && cursor <= newest, "{cursor} past {newest}");
}

/// A report that names no reviewed item still moves the cursor past the items the digest always
/// shows, which here are all of them.
#[test]
fn a_run_stopped_at_its_budget_without_a_reviewed_item_still_moves() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_run_stopped_at_its_budget_without_a_reviewed_item_still_moves",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(over_budget_silent, None);

    let (cursor, newest) = stopped_at_budget(&fixture);

    assert!(cursor > newest, "{cursor} within {newest}");
}

/// Runs `fixture`'s over-budget learner and checks what every budget stop shares: a partial run
/// whose report landed after a final turn that asked for it, and a cursor the run recorded.
/// Returns the cursor and the newest item's time.
fn stopped_at_budget(fixture: &Fixture) -> (i64, i64) {
    let (run, _) = fixture.run();

    assert_eq!(run.outcome, PARTIAL, "{}", run.summary);
    assert_eq!(run.summary, SUMMARY);
    let entries = fixture
        .memory
        .journal()
        .current(fixture.memory.scope())
        .unwrap();
    assert_eq!(entries[0].meta.origin, EntryOrigin::Learner(run.id));
    let cursor = fixture.cursor();
    assert_eq!(cursor, run.through_ms);
    let last_request = fixture.requests.lock().unwrap().last().cloned().unwrap();
    let asked: String = last_request.iter().filter_map(Message::user_text).collect();
    assert!(asked.contains(REPORT_NOW), "{asked}");
    let newest = timeline(&fixture.state, &fixture.project)
        .last()
        .map(|item| i64::try_from(item.at_ms).unwrap())
        .unwrap();
    (cursor, newest)
}

/// When the enforced pre-screen judges every item routine, the run is recorded as skipped with
/// no learner call, its decisions are billed, and the cursor still moves past what it read.
#[test]
fn a_run_with_nothing_salient_is_skipped() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_run_with_nothing_salient_is_skipped",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let state = StateDir::resolve().unwrap();
    let fixture = Fixture::new(script, Some(routine_decisions(&state)));

    let (run, usage) = fixture.run();

    assert_eq!(run.outcome, SKIPPED, "{} {}", run.summary, run.counts);
    assert_eq!(run.summary, NOTHING_SALIENT);
    let counts: RunCounts = serde_json::from_str(&run.counts).unwrap();
    assert_eq!(counts.skipped, SEEDED_MESSAGES, "{}", run.counts);
    assert!(fixture.requests.lock().unwrap().is_empty());
    assert!(!usage.is_empty());
    assert!(
        usage
            .iter()
            .all(|purpose| *purpose == LedgerPurpose::Decision)
    );
    assert!(fixture.cursor() > 0);
    assert_eq!(fixture.cursor(), run.through_ms);
}

/// A run asked for while the history index is behind says so and reads nothing, so the next one
/// reads the message that was not indexed yet.
#[test]
fn a_run_leaves_unindexed_history_to_the_next() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_run_leaves_unindexed_history_to_the_next",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(quiet_script, None);
    let state = fixture.state.path();
    let at_ms = u64::try_from(now_ms()).unwrap() - HOUR_MS;
    let project = fixture.project.display().to_string();
    save(state, &project, &[(at_ms, UNINDEXED.to_owned())]);

    let lock = state.join(INDEXER_LOCK_FILE);
    let indexing = try_exclusive_state_lock(&lock, LOCK_FILE_MODE).unwrap();
    assert!(indexing.is_some());
    let (behind, _) = fixture.run();
    drop(indexing);
    let (run, _) = fixture.run();

    let requests = fixture.requests.lock().unwrap();
    let read: String = requests[0].iter().filter_map(Message::user_text).collect();
    assert!(read.contains(UNINDEXED), "{read}");
    assert_eq!(
        (behind.outcome.as_str(), behind.summary.as_str()),
        (SKIPPED, INDEX_BEHIND)
    );
    assert_eq!(run.outcome, LEARNED, "{}", run.summary);
}

const CAP_NOTE: &str = "release-cap.md";
const CAP_TWIN: &str = "release-notes-cap.md";
const CAP_BODY: &str = "# Release notes word cap\nThe release notes file stays under 3,000 words; trim older bullets first.";
const CAP_TWIN_BODY: &str = "# Release notes word cap\nThe release notes file is capped at 3,000 words; trim an equal number elsewhere.";
const CAP_MERGED: &str = "# Release notes word cap\nThe release notes file stays under 3,000 words: trim older bullets, an equal number of words, before adding one.";
const WRITER_NOTE: &str = "storage-writer.md";
const WRITER_BODY: &str = "# Storage writer\nSession rows are written by `report_session_growth` in `src/storage_writer.rs`.";
const WRITER_REVISED: &str =
    "# Storage writer\nSession rows are written by `report_session_growth` in `src/writer.rs`.";
const RENAMED_TO: &str = "src/writer.rs";
const RENAMED_TEXT: &str = "pub fn report_session_growth() {}\n";
const MOVED_FACT: &str = "`report_session_growth` is defined in src/writer.rs";
const WIP_NOTE: &str = "proxy-wip.md";
const PORT_NOTE: &str = "dev-port.md";
const PORT_BODY: &str = "# Dev server\nThe dev server listens on port 4000.";
const PORT_REVISED: &str = "# Dev server\nThe dev server listens on port 5000.";
const PORT_MOVED: &str = "the dev server moved to port 5000";
const LEARNED_NOTHING: &str = "nothing new to keep";
const DREAMED: &str = "merged the word cap notes and fixed three stale notes";
const DREAM_OPS: usize = 4;
const RUNS_WITH_A_DREAM: usize = 2;
const WRITER_SESSION: &str = "ses_writer";

/// The learner finds the port note contradicted; the dreamer then merges the twin notes, fixes
/// the renamed path, retires the note whose unpushed commit is on main, and revises the port.
fn dream_script(evidence: &[String]) -> Script {
    let mut responses = Vec::from(reported(json!({
        "contradicted": [{"name": PORT_NOTE, "evidence": &evidence[..1], "reason": PORT_MOVED}],
        "summary": LEARNED_NOTHING,
    })));
    responses.extend(reported(json!({
        "ops": [
            {"op": "merge", "from": [CAP_NOTE, CAP_TWIN], "into": CAP_NOTE, "content": CAP_MERGED},
            {"op": "revise", "name": WRITER_NOTE, "content": WRITER_REVISED},
            {"op": "retire", "name": WIP_NOTE, "evidence": &evidence[..1]},
            {"op": "revise", "name": PORT_NOTE, "content": PORT_REVISED, "evidence": &evidence[..1]},
        ],
        "summary": DREAMED,
    })));
    Script {
        responses,
        ..Script::default()
    }
}

/// A learner run that changes nothing.
fn quiet_script(_: &[String]) -> Script {
    Script {
        responses: Vec::from(reported(json!({"summary": LEARNED_NOTHING}))),
        ..Script::default()
    }
}

impl Fixture {
    /// Forces a run and waits until `count` runs finished, the learner's and any dream after it.
    fn finish(&self, count: usize) -> Vec<LedgerPurpose> {
        self.finish_after(LearnerHandle::run_now, count)
    }

    /// Asks the learner through `ask` and waits until `count` runs finished.
    fn finish_after(&self, ask: fn(&LearnerHandle) -> bool, count: usize) -> Vec<LedgerPurpose> {
        assert!(ask(&self.learner.handle()));
        let mut usage = Vec::new();
        let mut finished = 0;
        while finished < count {
            match self.events.recv_timeout(RUN_WAIT).unwrap().event {
                AgentEvent::ModelUsage { purpose, .. } => usage.push(purpose),
                AgentEvent::LearnerActivity(activity)
                    if matches!(activity.step, LearnerStep::Finished { .. }) =>
                {
                    finished += 1;
                }
                _ => {}
            }
        }
        usage
    }

    fn body(&self, name: &str) -> Option<String> {
        self.memory
            .journal()
            .live(self.memory.scope(), name)
            .unwrap()
            .map(|entry| entry.body)
    }
}

/// A git repository in the project where `RENAMED_FROM` became `RENAMED_TO`, and a commit on
/// main a note still calls unpushed.
fn plant_repository(project: &Path) -> String {
    let src = project.join("src");
    fs::create_dir(&src).unwrap();
    fs::write(project.join(RENAMED_TO), RENAMED_TEXT).unwrap();
    for args in [
        &["init", "--quiet", "--initial-branch=main"][..],
        &["config", "user.email", "caudra@example.com"],
        &["config", "user.name", "Caudra"],
        &["config", "commit.gpgsign", "false"],
        &["add", "."],
        &["commit", "--quiet", "--message", "rename the writer"],
    ] {
        git(project, args);
    }
    Git::new(project).head().unwrap()
}

/// A seeded store dreams end to end: the planted duplicates merge, the renamed path and the
/// contradicted fact are revised, the note whose commit is on main is retired, all journaled as
/// the dream's with its spend under `learning` and no instruction file touched. Reverting one
/// operation and then the rest puts every note back.
#[test]
fn a_dream_repairs_a_seeded_store_and_reverts() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_dream_repairs_a_seeded_store_and_reverts",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(dream_script, None);
    let commit = plant_repository(&fixture.project);
    let wip_body = format!("# Proxy fix\nCommit {commit} is not pushed yet.");
    for (name, body) in [
        (CAP_NOTE, CAP_BODY),
        (CAP_TWIN, CAP_TWIN_BODY),
        (WRITER_NOTE, WRITER_BODY),
        (WIP_NOTE, wip_body.as_str()),
        (PORT_NOTE, PORT_BODY),
    ] {
        fixture
            .memory
            .write(name, body, &EntryOrigin::Session(WRITER_SESSION.to_owned()))
            .unwrap();
    }
    let before = |name: &str| fixture.body(name).unwrap();
    let planted: Vec<(&str, String)> = [CAP_NOTE, CAP_TWIN, WRITER_NOTE, WIP_NOTE, PORT_NOTE]
        .into_iter()
        .map(|name| (name, before(name)))
        .collect();

    let usage = fixture.finish(RUNS_WITH_A_DREAM);

    let store = LearningStore::open(&fixture.state).unwrap();
    let project = fixture.learner.handle().project().to_owned();
    let dream = store.last_run(&project, DREAM).unwrap().unwrap();
    assert_eq!(
        dream.outcome, LEARNED,
        "{} {}",
        dream.summary, dream.dropped
    );
    assert_eq!(dream.summary, DREAMED);
    let counts: RunCounts = serde_json::from_str(&dream.counts).unwrap();
    assert_eq!((counts.proposed, counts.applied), (DREAM_OPS, DREAM_OPS));
    let shown_fact = fixture
        .requests
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .any(|message| {
            message.content.iter().any(
                |block| matches!(block, ContentBlock::Text { text } if text.contains(MOVED_FACT)),
            )
        });
    assert!(shown_fact, "the dream was not told where the code moved");
    assert_eq!(
        fixture.body(CAP_NOTE).as_deref(),
        Some(format!("{CAP_MERGED}\n").as_str())
    );
    assert_eq!(fixture.body(CAP_TWIN), None);
    assert_eq!(
        fixture.body(WRITER_NOTE).as_deref(),
        Some(format!("{WRITER_REVISED}\n").as_str())
    );
    assert_eq!(fixture.body(WIP_NOTE), None);
    assert_eq!(
        fixture.body(PORT_NOTE).as_deref(),
        Some(format!("{PORT_REVISED}\n").as_str())
    );
    let port = fixture
        .memory
        .journal()
        .live(fixture.memory.scope(), PORT_NOTE)
        .unwrap()
        .unwrap();
    assert_eq!(port.meta.origin, EntryOrigin::Dream(dream.id));
    let instructions = fs::read_to_string(fixture.project.join(INSTRUCTION_FILE)).unwrap();
    assert_eq!(instructions, HAND_WRITTEN);
    assert!(!usage.is_empty());
    assert!(
        usage
            .iter()
            .all(|purpose| *purpose == LedgerPurpose::Learning)
    );

    let store_for = |_: &Place| Ok(Arc::clone(&fixture.memory));
    let retire_op = 2;
    let reverted =
        dream::revert_op(&store, dream.id, retire_op, &fixture.project, &store_for).unwrap();
    assert_eq!(reverted, Reverted::Reverted);
    assert_eq!(fixture.body(WIP_NOTE), Some(before(WIP_NOTE)));
    assert_eq!(fixture.body(CAP_TWIN), None);

    let (reverted, changed) =
        dream::revert_run(&store, dream.id, &fixture.project, &store_for).unwrap();
    assert_eq!((reverted, changed), (DREAM_OPS - 1, 0));
    for (name, body) in planted {
        assert_eq!(fixture.body(name), Some(body), "{name}");
    }
}

/// With nothing on the worklist, a learner run that changed no note is followed by no dream:
/// no run row and no model call beyond the learner's own.
#[test]
fn an_empty_worklist_makes_no_dream() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "an_empty_worklist_makes_no_dream",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(quiet_script, None);
    fixture
        .memory
        .write(NOTE, NOTE_BODY, &EntryOrigin::External)
        .unwrap();

    let (run, _) = fixture.run();
    let learner_requests = fixture.requests.lock().unwrap().len();
    let settled = fixture.events.recv_timeout(INDEX_BUDGET);

    assert_eq!(run.outcome, LEARNED, "{}", run.summary);
    assert!(
        settled.is_err_and(|error| error == flume::RecvTimeoutError::Timeout),
        "a dream ran"
    );
    assert_eq!(fixture.requests.lock().unwrap().len(), learner_requests);
    let store = LearningStore::open(&fixture.state).unwrap();
    let project = fixture.learner.handle().project().to_owned();
    assert_eq!(store.last_run(&project, DREAM).unwrap(), None);
}

/// Notes that each name a source file that is gone, one more than a dream rereads.
const GONE: [&str; MAX_NOTES + 1] = ["alder", "birch", "cedar", "dogwood", "elm", "fir", "ginkgo"];
const SOURCE_DIR: &str = "src";
const CHECKED: &str = "checked the notes that name gone files";
const CATCH_UP_DREAMS: usize = 2;

/// A learner run that changes nothing, then [`CATCH_UP_DREAMS`] dreams that change nothing.
fn catch_up_script(_: &[String]) -> Script {
    let mut responses = Vec::from(reported(json!({"summary": LEARNED_NOTHING})));
    for _ in 0..CATCH_UP_DREAMS {
        responses.extend(reported(json!({"summary": CHECKED})));
    }
    Script {
        responses,
        ..Script::default()
    }
}

impl Fixture {
    /// Puts every [`GONE`] note on the worklist: each names a file missing from a directory
    /// that exists.
    fn plant_gone_notes(&self) {
        fs::create_dir(self.project.join(SOURCE_DIR)).unwrap();
        for name in GONE {
            let body = format!("# {name}\nEdit `{SOURCE_DIR}/{name}.rs` first.");
            self.memory
                .write(
                    &format!("{name}.md"),
                    &body,
                    &EntryOrigin::Session(WRITER_SESSION.to_owned()),
                )
                .unwrap();
        }
    }

    /// Waits out a quiet spell, then returns the outcomes of the project's dreams, oldest
    /// first, and whether the quiet spell held.
    fn dreams_once_quiet(&self) -> (Vec<String>, bool) {
        let quiet = self
            .events
            .recv_timeout(INDEX_BUDGET)
            .is_err_and(|error| error == flume::RecvTimeoutError::Timeout);
        let mut outcomes: Vec<String> = LearningStore::open(&self.state)
            .unwrap()
            .runs(self.learner.handle().project(), GONE.len())
            .unwrap()
            .into_iter()
            .filter(|run| run.kind == DREAM)
            .map(|run| run.outcome)
            .collect();
        outcomes.reverse();
        (outcomes, quiet)
    }
}

/// With more notes on the worklist than one dream rereads, a second dream follows the first
/// at once, and none follows once the worklist is empty.
#[test]
fn dreams_catch_up_until_the_worklist_is_empty() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "dreams_catch_up_until_the_worklist_is_empty",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(catch_up_script, None);
    fixture.plant_gone_notes();

    fixture.finish(1 + CATCH_UP_DREAMS);

    let (dreams, quiet) = fixture.dreams_once_quiet();
    assert_eq!(dreams, [LEARNED; CATCH_UP_DREAMS]);
    assert!(quiet, "a dream ran after the worklist emptied");
}

/// A dream that fails leaves its notes on the worklist, and no dream follows it at once.
#[test]
fn a_failed_dream_stops_the_catch_up() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_failed_dream_stops_the_catch_up",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(quiet_script, None);
    fixture.plant_gone_notes();

    fixture.finish(2);

    let (dreams, quiet) = fixture.dreams_once_quiet();
    assert_eq!(dreams, [FAILED]);
    assert!(quiet, "a dream followed a failed one");
}

/// [`CATCH_UP_DREAMS`] dreams that change nothing, and no learner report.
fn dreams_only_script(_: &[String]) -> Script {
    Script {
        responses: (0..CATCH_UP_DREAMS)
            .flat_map(|_| reported(json!({"summary": CHECKED})))
            .collect(),
        ..Script::default()
    }
}

/// No forced wake, worklist candidate, or live provider: the idle dream pump
/// must discover the operator's durable request and apply the reviewed move.
#[test]
fn placement_review_wakes_an_idle_pump_and_moves_local_to_shared() {
    use caudra_storage::memory_collections::Collection;
    use caudra_storage::memory_journal::MemoryJournal;
    use caudra_storage::memory_placement::ReviewSpec;
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "placement_review_wakes_an_idle_pump_and_moves_local_to_shared",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let f = Fixture::new(
        |_| Script {
            responses: reported(json!({"placements":[{"item":0,"to":"default"}]})).into(),
            ..Script::default()
        },
        None,
    );
    let exact = format!("---\r\ntags: [private]\r\n---\r\n{NOTE_BODY}");
    f.memory
        .write(NOTE, &exact, &EntryOrigin::External)
        .unwrap();
    let catalog = dream::placement::catalog(&f.state, &f.project).unwrap();
    let row = &catalog[f.memory.scope()];
    let scopes = catalog.keys().cloned().collect::<Vec<_>>();
    let j = MemoryJournal::open(&f.state).unwrap();
    let project = f.project.to_str().unwrap();
    let spec = ReviewSpec {
        metadata: row.metadata(),
        changes: json!([]),
        reason: "manual".into(),
        preview: false,
        add_nodes: vec![],
    };
    assert!(
        j.start_placement(
            &row.meta,
            project,
            &scopes,
            &j.checkout_authority(&scopes, &crate::projects::binding_location(&f.project).0)
                .unwrap(),
            &crate::projects::binding_location(&f.project).0,
            &spec
        )
        .unwrap()
        .is_some()
    );
    let until = Instant::now() + RUN_WAIT;
    loop {
        let progress = j
            .placement_progress(f.memory.scope(), project, None)
            .unwrap()
            .unwrap();
        if progress.status == "completed" {
            assert_eq!(
                (
                    progress.reviewed,
                    progress.proposed,
                    progress.moved,
                    progress.failed
                ),
                (1, 0, 1, 0)
            );
            break;
        }
        assert!(
            Instant::now() < until,
            "placement did not finish: {progress:?}"
        );
        f.events
            .recv_timeout(until.saturating_duration_since(Instant::now()))
            .unwrap();
    }
    assert!(j.live(f.memory.scope(), NOTE).unwrap().is_none());
    let learning = LearningStore::open(&f.state).unwrap();
    let run = learning
        .runs(f.learner.handle().project(), 4)
        .unwrap()
        .into_iter()
        .find(|r| !learning.edits(r.id).unwrap().is_empty())
        .unwrap();
    assert!(dream::placement::may_inspect(
        &f.state, &f.project, &learning, run.id
    ));
    assert!(!dream::placement::may_inspect(
        &f.state,
        &f.project.join("other"),
        &learning,
        run.id
    ));
    assert!(learning.transcript(run.id).unwrap().is_none());
    let at = |place: &Place| place.store(&f.state, &f.project);
    let shared = at(&Place::Collection(Collection::fallback())).unwrap();
    assert_eq!(shared.file(NOTE).unwrap().as_ref(), Some(&exact));
    assert_eq!(
        shared
            .journal()
            .live(shared.scope(), NOTE)
            .unwrap()
            .unwrap()
            .body,
        NOTE_BODY
    );
    // Frontmatter alone doesn't affect the journal hash. Undo still requires
    // the exact image that the unattended move left on disk.
    let note = shared.source().dir().join(NOTE);
    fs::write(&note, NOTE_BODY).unwrap();
    assert_eq!(
        dream::revert_op(&learning, run.id, 0, &f.project, &at).unwrap(),
        Reverted::Changed
    );
    fs::write(&note, &exact).unwrap();
    assert_eq!(
        dream::revert_op(&learning, run.id, 0, &f.project, &at).unwrap(),
        Reverted::Reverted
    );
    assert_eq!(f.memory.file(NOTE).unwrap().as_ref(), Some(&exact));
    f.memory.forget(NOTE).unwrap();
    assert!(learning.edits(run.id).unwrap().is_empty());
}

/// A dream asked for runs without a learner run first. On an empty worklist it records a run
/// that says so; on more notes than one dream rereads, the dreams catch up back to back.
#[test]
fn a_dream_asked_for_skips_the_learner() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_dream_asked_for_skips_the_learner",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::seeded(dreams_only_script, None, 1);

    fixture.finish_after(LearnerHandle::dream_now, 1);
    let idle = fixture.last_run();
    assert_eq!(
        (
            idle.kind.as_str(),
            idle.outcome.as_str(),
            idle.summary.as_str()
        ),
        (DREAM, SKIPPED, NOTHING_TO_DREAM)
    );
    assert!(fixture.requests.lock().unwrap().is_empty());

    fixture.plant_gone_notes();
    fixture.finish_after(LearnerHandle::dream_now, CATCH_UP_DREAMS);

    let (dreams, quiet) = fixture.dreams_once_quiet();
    assert_eq!(dreams, [SKIPPED, LEARNED, LEARNED]);
    assert!(quiet, "a dream ran after the worklist emptied");
    let store = LearningStore::open(&fixture.state).unwrap();
    let project = fixture.learner.handle().project().to_owned();
    assert_eq!(store.last_run(&project, LEARN).unwrap(), None);
}

/// The first of the [`GONE`] notes, which a dream rereads first.
const UNREAD: &str = "alder.md";
const LOCKED: &str = "database is locked";
const UNREADABLE: &str = "history could not be searched";
const NEW_NOTE: &str = "release-checklist.md";
const NEW_BODY: &str = "# Release checklist\nTag the release only after the notes merge.";
const OWNER: &str = "an-earlier-process";
const EARLIER_LEASE_MS: i64 = 1;

/// Runs no snippet: every run ends the way a journal behind a held write lock ended it.
struct LockedRunner;

impl ScriptRunner for LockedRunner {
    fn run(&self, _: ScriptRun) -> RunFuture {
        Box::pin(async {
            ScriptOutcome {
                output: Some(ScriptOutput::refused(ScriptStatus::Unavailable, LOCKED)),
                ..ScriptOutcome::default()
            }
        })
    }
}

/// One `code` call, then a report that leaves [`UNREAD`] unresolved.
fn unreadable_script(_: &[String]) -> Script {
    let mut responses = vec![response(
        vec![ContentBlock::tool_use(
            "c1",
            CODE_TOOL_NAME,
            json!({"code": SNIPPET}),
        )],
        StopReason::ToolUse,
    )];
    responses.extend(reported(json!({
        "unresolved": [{"name": UNREAD, "reason": UNREADABLE}],
        "summary": UNREADABLE,
    })));
    Script {
        responses,
        ..Script::default()
    }
}

/// A dream whose history lookups the host failed is deferred: the note it left unresolved stays
/// on the worklist, the notes it settled rest, and no dream follows it at once.
#[test]
fn a_dream_that_cannot_read_history_is_deferred() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_dream_that_cannot_read_history_is_deferred",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    install(Arc::new(LockedRunner));
    let fixture = Fixture::seeded(unreadable_script, None, 1);
    fixture.plant_gone_notes();

    fixture.finish_after(LearnerHandle::dream_now, 1);

    let (dreams, quiet) = fixture.dreams_once_quiet();
    assert_eq!(dreams, [DEFERRED]);
    assert!(quiet, "a dream followed a deferred one");
    let dreamed = fixture
        .memory
        .journal()
        .dreamed(fixture.memory.scope())
        .unwrap();
    assert!(!dreamed.contains_key(UNREAD));
    assert_eq!(dreamed.len(), MAX_NOTES - 1);
}

/// A report that leaves [`NEW_NOTE`] unresolved without a lookup, sent twice, then a close.
fn unlooked_script(_: &[String]) -> Script {
    let report = json!({
        "unresolved": [{"name": NEW_NOTE, "reason": UNREADABLE}],
        "summary": UNREADABLE,
    });
    let mut responses = vec![response(
        vec![ContentBlock::tool_use(
            "r0",
            STRUCTURED_OUTPUT_TOOL,
            report.clone(),
        )],
        StopReason::ToolUse,
    )];
    responses.extend(reported(report));
    Script {
        responses,
        ..Script::default()
    }
}

/// A dream that leaves a new note unresolved without looking anything up is answered once with
/// a request to look it up, and its next report is taken.
#[test]
fn a_dream_that_looks_nothing_up_is_sent_back_once() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_dream_that_looks_nothing_up_is_sent_back_once",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::seeded(unlooked_script, None, 1);
    let project = fixture.learner.handle().project().to_owned();
    let store = LearningStore::open(&fixture.state).unwrap();
    let earlier = now_ms() - i64::try_from(HOUR_MS).unwrap();
    let begun = store
        .begin(
            &project,
            OWNER,
            earlier,
            EARLIER_LEASE_MS,
            earlier,
            DREAM,
            None,
        )
        .unwrap()
        .unwrap();
    store
        .finish(
            &project,
            OWNER,
            begun.id,
            earlier,
            &FinishedRun {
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
            },
        )
        .unwrap();
    fixture
        .memory
        .write(
            NEW_NOTE,
            NEW_BODY,
            &EntryOrigin::Session(WRITER_SESSION.to_owned()),
        )
        .unwrap();

    fixture.finish_after(LearnerHandle::dream_now, 1);

    let dream = store.last_run(&project, DREAM).unwrap().unwrap();
    assert_eq!(
        dream.outcome, LEARNED,
        "{} {}",
        dream.summary, dream.dropped
    );
    let requests = fixture.requests.lock().unwrap();
    let nudges = requests
        .last()
        .unwrap()
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| matches!(block, ContentBlock::ToolResult { .. }))
        .filter(|block| {
            serde_json::to_string(block)
                .unwrap()
                .contains(LOOK_UP_FIRST)
        })
        .count();
    assert_eq!(nudges, 1);
}

const RETIRED: &str = "alder.md";
const KEPT: &str = "birch.md";
const ELSEWHERE: &str = "Elsewhere";
const ACTOR: &str = "test";

/// A learner that keeps a note for each cited session, then a dream that retires a note for each.
fn both_sessions_script(evidence: &[String]) -> Script {
    let mut responses = Vec::from(reported(json!({
        "memory": [
            {"name": NOTE, "content": NOTE_BODY, "evidence": &evidence[..1]},
            {"name": NEW_NOTE, "content": NEW_BODY, "evidence": &evidence[1..]},
        ],
        "summary": SUMMARY,
    })));
    responses.extend(reported(json!({
        "ops": [
            {"op": "retire", "name": RETIRED, "evidence": &evidence[..1]},
            {"op": "retire", "name": KEPT, "evidence": &evidence[1..]},
        ],
        "summary": CHECKED,
    })));
    Script {
        responses,
        ..Script::default()
    }
}

/// A session of the project that belongs to another space is neither shown to the learner nor
/// evidence for what it or a dream reports.
#[test]
fn learning_reads_only_its_own_sessions() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "learning_reads_only_its_own_sessions",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::new(both_sessions_script, None);
    fixture.plant_gone_notes();
    let foreign: HistoryRef = fixture.cited[1].parse().unwrap();
    let moved = SessionDatabase::open_state(&fixture.state)
        .unwrap()
        .spaces()
        .move_sessions(&[foreign.session], space(&fixture.state, ELSEWHERE), ACTOR);
    assert_eq!(moved.unwrap(), 1);

    fixture.finish(RUNS_WITH_A_DREAM);

    let requests = serde_json::to_string(&*fixture.requests.lock().unwrap()).unwrap();
    let [own_text, foreign_text] = [0, SEEDED_MESSAGES / 2].map(|index| seeded_text(QUERY, index));
    assert!(requests.contains(&own_text));
    assert!(!requests.contains(&foreign_text));
    assert!(fixture.body(NOTE).is_some());
    assert_eq!(fixture.body(NEW_NOTE), None);
    assert_eq!(fixture.body(RETIRED), None);
    assert!(fixture.body(KEPT).is_some());
}

const PROBLEM_NOTE: &str = "flaky-upload.md";
const PROBLEM_ATTEMPTS: usize = 2;
const LEARNED_SKILL: &str = "release";
const DREAMED_SKILL: &str = "dev-database";
const SKILL_DESCRIPTION: &str = "Use when the task needs this project's routine.";
const SKILL_STEPS: &str = "1. Run make prepare.\n2. Run make check.";
const DRAFTED: &str = "drafted a skill";
const GONE_NOTE: &str = "alder.md";
const GONE_SOURCE: &str = "alder";

/// A problem record of two failed fixes, each attempt citing a session of its own.
fn problem_record(evidence: &[String]) -> String {
    format!(
        "# Problem: upload_resumes resets its connection\n\
         Current recommendation: bind each test server to port 0.\n\
         Hypothesis: two tests share port 8080.\n\n\
         ## Attempts\n\
         - 2026-11-01 · {} · retry loop · resets are transient · passes · still fails · CI\n\
         - 2026-11-02 · {} · longer startup wait · server binds late · prediction not recorded · still fails · CI",
        evidence[0], evidence[1]
    )
}

fn skill(name: &str, evidence: &[String]) -> Value {
    json!({"name": name, "description": SKILL_DESCRIPTION, "content": SKILL_STEPS, "evidence": evidence})
}

/// The learner records a problem and drafts a skill; the dream after it, over a note naming a
/// file that is gone, drafts another.
fn skill_script(evidence: &[String]) -> Script {
    let mut responses = Vec::from(reported(json!({
        "memory": [{"name": PROBLEM_NOTE, "content": problem_record(evidence), "evidence": evidence}],
        "skills": [skill(LEARNED_SKILL, evidence)],
        "summary": SUMMARY,
    })));
    responses.extend(reported(json!({
        "skills": [skill(DREAMED_SKILL, evidence)],
        "summary": DRAFTED,
    })));
    Script {
        responses,
        ..Script::default()
    }
}

/// History with repeated failed fixes yields one problem record listing both attempts. The skill
/// drafts the learner and the dream report only wait in `/learn`: nothing reaches the skills
/// directory until one is accepted, which writes exactly the draft, and the rejected one is
/// never written.
#[test]
fn a_problem_record_lands_and_skill_drafts_wait_for_review() {
    if env::var_os(ISOLATED_ENV).is_none() {
        run_isolated(
            "a_problem_record_lands_and_skill_drafts_wait_for_review",
            TempDir::new().unwrap().path(),
        );
        return;
    }
    let fixture = Fixture::seeded(skill_script, None, SKILL_SESSIONS);
    fs::create_dir(fixture.project.join(SOURCE_DIR)).unwrap();
    let gone = format!("# {GONE_SOURCE}\nEdit `{SOURCE_DIR}/{GONE_SOURCE}.rs` first.");
    fixture
        .memory
        .write(
            GONE_NOTE,
            &gone,
            &EntryOrigin::Session(WRITER_SESSION.to_owned()),
        )
        .unwrap();

    fixture.finish(RUNS_WITH_A_DREAM);

    let store = LearningStore::open(&fixture.state).unwrap();
    let project = fixture.learner.handle().project().to_owned();
    let runs = store.runs(&project, RUNS_WITH_A_DREAM).unwrap();
    for run in &runs {
        assert_eq!(run.outcome, LEARNED, "{} {}", run.summary, run.counts);
        let counts: RunCounts = serde_json::from_str(&run.counts).unwrap();
        assert_eq!(counts.awaiting, 1, "{} {}", run.kind, run.counts);
    }
    let record = fixture.body(PROBLEM_NOTE).unwrap();
    assert_eq!(problem::attempts(&record), Some(PROBLEM_ATTEMPTS));
    let skills_dir = project_skill_dir(&fixture.project);
    assert!(!skills_dir.exists());

    let drafts = store.target_edits(&project, SKILL_TARGET).unwrap();
    assert_eq!(drafts.len(), 2);
    assert!(
        drafts
            .iter()
            .all(|draft| draft.proposal == Some(Proposal::Open))
    );
    let draft = |name: &str| {
        drafts
            .iter()
            .find(|draft| draft.edit.path.contains(name))
            .unwrap()
    };
    let (learned, dreamed) = (draft(LEARNED_SKILL), draft(DREAMED_SKILL));
    let store_for = |_: &Place| Ok(Arc::clone(&fixture.memory));
    assert!(dream::accept_op(&store, learned.run_id, learned.op.unwrap(), &store_for).unwrap());
    assert!(store.reject(dreamed.run_id, dreamed.op.unwrap()).unwrap());

    let written = |name: &str| fs::read_to_string(skills_dir.join(name).join(SKILL_FILE)).ok();
    assert_eq!(written(LEARNED_SKILL), learned.edit.after);
    assert_eq!(written(DREAMED_SKILL), None);
    assert!(!skills_dir.join(DREAMED_SKILL).exists());

    let reverted = dream::revert_op(
        &store,
        learned.run_id,
        learned.op.unwrap(),
        &fixture.project,
        &store_for,
    )
    .unwrap();
    assert_eq!(reverted, Reverted::Reverted);
    assert_eq!(written(LEARNED_SKILL), None);
}
