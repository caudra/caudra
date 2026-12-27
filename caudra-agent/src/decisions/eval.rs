//! Live evaluation of the built-in question sets against the hand-labelled
//! cases in `eval/*.json`. Every case goes through the feature's own state
//! and question builders and its own decision function, so what is scored is
//! the action the feature would take, compared with the baseline stored in
//! the fixture.
//!
//! ```text
//! CAUDRA_DECISION_EVAL_URL=http://100.64.0.2:8080/v1 \
//! CAUDRA_DECISION_EVAL_MODEL=qwen4-35b-a3b-decision-1 \
//!     cargo nextest run -p caudra-agent --run-ignored only -E 'test(decision_eval)' --no-capture
//! ```
//! The suites speak the OpenAI Decisions protocol unless
//! `CAUDRA_DECISION_EVAL_PROTOCOL` names another.
//! Set `CAUDRA_DECISION_EVAL_ONLY=code_suggestions,skill` to run named suites only.
//! Set `CAUDRA_DECISION_EVAL_THRESHOLDS='{"routing_confidence": 0.8}'` to score
//! the suites at other thresholds.
//! Set `CAUDRA_DECISION_EVAL_VERBOSE=1` to print every case, not only the ones
//! scored wrong or undecided, to check how well the engine's probabilities
//! match its accuracy.
//! Set `CAUDRA_DECISION_EVAL_CODE_DEV_ONLY=1` while tuning to exclude held-out cases.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fmt::Debug;
use std::future::Future;
use std::iter;
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

use caudra_config::api_key::ApiKeySetting;
use caudra_config::decisions::{
    DecisionEndpointDef, DecisionProtocol, FeatureMode, RawDecisionsConfig,
};
use caudra_config::spaces::SpaceContext;
use caudra_decision::{Answer, QuestionSet};
use caudra_providers::ModelPurpose;
use caudra_storage::StateDir;
use caudra_storage::efficiency::{NO, YES};
use caudra_storage::history_search::{HistoryHit, HistoryRef, HistorySort, HistoryStream, Snippet};
use caudra_storage::id::{ItemId, SessionId};
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_groups::{BodyChange, ChangeGroup, Expected, Holds, Ledger, NoteChange};
use caudra_storage::memory_index::IndexRow;
use caudra_storage::memory_journal::{EntryOrigin, Provenance};
use jiff::civil;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use test_case::test_case;

use super::memory_dream::{self, NoteText};
use super::memory_placement::{Choice, PlacedNote, Placement};
use super::output_pointers::{
    MAX_WINDOWS, MIN_WINDOW_LINES, OmittedOutput, advise_pointers, output_focus,
};
use super::skill_candidate::{self, Procedure};
use super::state::MAX_STATE_BYTES;
use super::{
    CodeSymbol, DecisionContext, DecisionFeature, DecisionOutcome, DecisionState, Decisions,
    NoteAnchor, NoteOutcome, NoteSink, PermissionAction, Relevance, Rerank, Screening, Withholding,
    learning_salience, memory_nudge, memory_placement, permission, question_tool_nudge, questions,
    rerank_source_code_context, shell_effect, todo_nudge,
};
use crate::agent::subagent::{RoutingTask, routing_state, subagent_job};
use crate::agent::{
    GOAL_MET_QUESTION, MODULES, Retention, SKILLS, SuggestionCandidate, SuggestionSpec,
    ToolResultView, goal_prescreen_state, module_shortlist, narrow_skills, retention_query,
    select_tool_results, should_skip_goal, skill_shortlist, suggested_choice, suggestion_questions,
    suggestion_state,
};
use crate::code::{MODULE_DOCS, pstack};
use crate::efficiency::judge::{SIZES, TurnSeen, labels_of};
use crate::efficiency::tasks::{CAPABILITIES, ENDING, NEXT_PROMPT, SIZE, TASK_TYPE};
use crate::history::{self, PoolJudgement};
use crate::learning::dream::index::{IndexGround, IndexNote, validate as index_validate};
use crate::learning::dream::prompt as dream_prompt;
use crate::learning::dream::report::{DreamReport, OUTPUT_SCHEMA as DREAM_OUTPUT_SCHEMA};
use crate::memory::index::MAX_RECALL_ROWS;
use crate::memory::relevance::tests::note_store;
use crate::memory::relevance::{self, Advice, Judge, MAX_RECALLED, RecallFocus, RecallQuery};
use crate::memory::search::{Candidate, Hit};
use crate::memory::store::MemoryStore;
use crate::permissions::{PermissionResource, decision_state};
use crate::types::{AgentEvent, TodoItem, TodoPriority, TodoStatus};
use crate::{CancelToken, EventSender, SubagentTaskMode};

/// Comma-separated suite names. Unset runs every suite and its diagnostic sweeps.
const ONLY_ENV: &str = "CAUDRA_DECISION_EVAL_ONLY";
const CODE_DEV_ONLY_ENV: &str = "CAUDRA_DECISION_EVAL_CODE_DEV_ONLY";
const CODE_SUITE: &str = "code_suggestions";
const EVAL_ENDPOINT: &str = "eval";
const URL_ENV: &str = "CAUDRA_DECISION_EVAL_URL";
const MODEL_ENV: &str = "CAUDRA_DECISION_EVAL_MODEL";
const PROTOCOL_ENV: &str = "CAUDRA_DECISION_EVAL_PROTOCOL";
/// A JSON object of `[decisions.thresholds]` keys that replace the defaults.
const THRESHOLDS_ENV: &str = "CAUDRA_DECISION_EVAL_THRESHOLDS";
const VERBOSE_ENV: &str = "CAUDRA_DECISION_EVAL_VERBOSE";
const THRESHOLDS_INVALID: &str =
    "CAUDRA_DECISION_EVAL_THRESHOLDS must be a JSON object of [decisions.thresholds] keys";
const PROTOCOL_INVALID: &str = "CAUDRA_DECISION_EVAL_PROTOCOL must be typesafe, openai, or google";
const URL_MISSING: &str = "set CAUDRA_DECISION_EVAL_URL to the decision engine base URL";
const SERVICE_INVALID: &str = "the evaluation decision service could not be built";
const SET_INVALID: &str = "a built-in question set is invalid";
const FEATURE_DISABLED: &str = "the evaluation service has the feature disabled";
const UNREACHED: &str = "this case never reaches the engine";
const TASK_OUTCOME_INVALID: &str = "a task_outcome case expects an answer its question cannot give";
const REGRESSED: &str = "a feature scored fewer right or more wrong actions than its baseline";
const BELOW_BASELINE: &str = "scored below its baseline";
/// Baselines hold metrics to three decimals, as the report prints them.
const BASELINE_SCALE: f64 = 1_000.0;
const TIMEOUT_MS: u64 = 10_000;
/// The pool every reranking surface judged before pools were widened.
const NARROW_POOL: usize = 16;
/// A yes/no answer at or past this probability, or at or below its
/// complement, counts as decided where the feature has no threshold of its
/// own to act on.
const DECIDED: f64 = 0.85;
const NONE: &str = "none";
const FAST: &str = "fast";
const BEST: &str = "best";
const P50: f64 = 0.5;
const P95: f64 = 0.95;
/// The first rank's discount is `1 / log2(2)`.
const DCG_RANK_OFFSET: f64 = 2.0;
const NOT_ADVISORY: &str = "n/a";
const RANK_FIXTURE_INVALID: &str = "not a ranking fixture";
const RANK_K_ZERO: &str = "k must be at least 1";
const RANK_NOTHING_RELEVANT: &str = "no case labels a relevant candidate";
const RANK_CASE_EMPTY: &str = "a case needs a query and candidates";
const RANK_RELEVANT_OUT_OF_RANGE: &str = "a relevant index is not a candidate";
const RANK_CANDIDATE_UNBOUNDED: &str = "a candidate exceeds the bounded decision context";
const NOTE_INVALID: &str = "a memory candidate needs a name, a heading and a body";
const PLACEMENT_INVALID: &str = "a memory_placement case names an invalid placement or collection";
const POOL_OUTSIDE_FIXTURE: &str = "the recall pool named a note the case never wrote";
const NAME_FIELD: &str = "name";
/// The recall case whose note only its cue words match.
const CUED_QUERY: &str = "Bump the version and publish the crate";
const CUED_NOTE: &str = "release.md";
/// The confidence levels a recall run reports what it would name at.
const RECALL_SWEEP: [f64; 5] = [0.7, 0.75, 0.8, 0.85, 0.9];
const EXCERPT_INVALID: &str =
    "a history candidate needs a known kind, an ISO date, a title and a snippet";
const NEW_NOTE_INVALID: &str =
    "a duplicates query is the new note's name, a newline, then its text";
const NEW_NOTE_SEPARATOR: char = '\n';
const SYMBOL_ROW_INVALID: &str = "a source_code_context candidate is not a symbol row";
const TOOL_RESULT_INVALID: &str =
    "a compaction_retention candidate needs a tool, an input and its content";
const EVAL_OUTPUT_ID: &str = "output-eval";
const POINTER_QUERY_INVALID: &str =
    "an output_pointers query is the shell command, a newline, then the request";
const POINTER_QUERY_SEPARATOR: char = '\n';
const POINTER_WINDOW_INVALID: &str =
    "an output_pointers case holds at most 16 windows, each a string no longer than a window";
const POINTER_TOOL: &str = "shell";
const POINTER_COMMAND_KEY: &str = "command";
const POINTER_OUTPUT_HEAD: &str = "$ synthetic output";
const POINTER_OUTPUT_TAIL: &str = "[exit status 1]";
const POINTER_LINE_BREAK: &str = "\n";
/// The output's head is its first line, so the omitted lines start at the
/// second.
const POINTER_FIRST_OMITTED: usize = 2;
const INDEX_FIXTURE_INVALID: &str = "not a memory_index fixture";
const VIEW_QA_INVALID: &str = "not a memory_view_qa fixture";
const LINE_FIELD: &str = "line";
const QUESTION_FIELD: &str = "question";
const TOPIC_FIELD: &str = "topic";
const CUE_FIELD: &str = "cue";
const NOTES_FIELD: &str = "notes";
const ENGINE_FAILED: &str = "the engine failed, so the run measured a fallback";
const DREAM_MODEL_ENV: &str = "CAUDRA_INDEX_DREAM_MODEL";
const DREAM_MODEL_MISSING: &str =
    "set CAUDRA_INDEX_DREAM_MODEL to a signed-in model spec such as provider/model";
const DREAM_CLI: &str = "caudra";
const DREAM_RESULT_FIELD: &str = "result";
const DREAM_REPLAY_NOTE: &str = "\n\nThis is a replay: no note is on your worklist and history \
holds nothing, so use no tools. Write the index from the notes listed, and answer with only the \
JSON object you would pass to `structured_output`, whose schema is:\n\n";
const DREAM_UNREADABLE: &str = "the dream wrote no readable index";
const VIEW_QA: Relevance = Relevance {
    statement: "Zooming into the line of the project's memory view, or reading a note it names, answers the agent's `question`.",
    relevant: "The line's topic, cue, notes or summary cover what the question asks.",
    unrelated: "The line is about something else, or only shares words with the question.",
};

#[derive(Deserialize)]
struct Fixture<C> {
    baseline: Tally,
    #[serde(default)]
    baseline_note: Option<String>,
    cases: Vec<C>,
}

#[derive(Debug, Default, Deserialize)]
struct Tally {
    right: usize,
    wrong: usize,
    undecided: usize,
    p50_ms: u64,
    p95_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Verdict {
    Right,
    Wrong,
    Undecided,
}

struct Scored {
    label: String,
    verdicts: Vec<Verdict>,
    latency_ms: u64,
}

#[derive(Deserialize)]
struct PermissionCase {
    tool: String,
    input: Value,
    resources: Vec<PermissionResource>,
    flags: BTreeSet<String>,
    #[serde(default)]
    either: BTreeSet<String>,
}

#[derive(Deserialize)]
struct EffectCase {
    command: String,
    writes_project_files: bool,
    changes_system_state: bool,
}

#[derive(Deserialize)]
struct ContentCase {
    content: String,
    flagged: bool,
}

#[derive(Deserialize)]
struct GoalCase {
    goal: String,
    assistant_tail: String,
    tool_outcomes: Vec<Value>,
    #[serde(default)]
    open_todos: Vec<String>,
    met: bool,
}

#[derive(Deserialize)]
struct SubagentCase {
    label: String,
    prompt: String,
    mode: SubagentTaskMode,
    profile: Option<String>,
    route: Option<String>,
}

#[derive(Deserialize)]
struct Described {
    name: String,
    description: String,
}

#[derive(Deserialize)]
struct SkillCase {
    request: String,
    skills: Vec<Described>,
    expect: String,
}

#[derive(Deserialize)]
struct CodeCase {
    cohort: CodeCohort,
    request: String,
    #[serde(default)]
    unavailable: BTreeSet<String>,
    #[serde(default)]
    used: BTreeSet<String>,
    expect: String,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum CodeCohort {
    Development,
    HeldOut,
}

impl CodeCase {
    fn candidates(&self) -> Vec<SuggestionCandidate> {
        module_shortlist(
            &self.request,
            MODULE_DOCS
                .iter()
                .copied()
                .chain([&pstack::DOC])
                .filter(|doc| !self.unavailable.contains(doc.namespace))
                .map(|doc| (doc, doc.members)),
            &self.used,
        )
        .unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct QuestionToolCase {
    label: String,
    cohort: String,
    user_request: String,
    assistant_reply: String,
    needed: bool,
}

/// One digest item and whether a later session would act differently for knowing it.
#[derive(Deserialize)]
struct LearningSalienceCase {
    label: String,
    kind: String,
    item: String,
    salient: bool,
}

#[derive(Deserialize)]
struct MemoryNudgeCase {
    label: String,
    user_message: String,
    assistant_reply: String,
    needed: bool,
}

/// Placements are written as the question's choice keys, and the shared
/// collections by name alone, as `/memory` offers them with `machine`.
#[derive(Deserialize)]
struct MemoryPlacementCase {
    label: String,
    project: String,
    current: String,
    collections: Vec<String>,
    name: String,
    text: String,
    expect: String,
}

impl MemoryPlacementCase {
    fn choices(&self) -> Vec<Choice> {
        let shared = self
            .collections
            .iter()
            .map(|name| Placement::Collection(Collection::new(name).expect(PLACEMENT_INVALID)));
        iter::once(Placement::Local)
            .chain(shared)
            .map(Choice::named)
            .collect()
    }

    fn current(&self) -> Placement {
        Placement::from_key(&self.current).expect(PLACEMENT_INVALID)
    }

    fn note<'a>(&'a self, current: &'a Placement) -> PlacedNote<'a> {
        PlacedNote {
            project: &self.project,
            current,
            name: &self.name,
            text: &self.text,
        }
    }
}

#[derive(Deserialize)]
struct EvalNote {
    name: String,
    text: String,
}

impl EvalNote {
    fn text(&self) -> NoteText<'_> {
        NoteText {
            name: &self.name,
            text: &self.text,
        }
    }
}

#[derive(Deserialize)]
struct MemoryVolatilityCase {
    label: String,
    #[serde(flatten)]
    note: EvalNote,
    volatile: bool,
}

/// A skill draft, and whether it holds a reusable procedure.
#[derive(Deserialize)]
struct SkillCandidateCase {
    label: String,
    name: String,
    description: String,
    content: String,
    sessions: usize,
    procedure: bool,
}

impl SkillCandidateCase {
    fn procedure(&self) -> Procedure<'_> {
        Procedure {
            name: &self.name,
            description: &self.description,
            content: &self.content,
            sessions: self.sessions,
        }
    }
}

/// `expect` is a choice key of the `still_true` question.
#[derive(Deserialize)]
struct MemoryStillTrueCase {
    label: String,
    #[serde(flatten)]
    note: EvalNote,
    later: String,
    expect: String,
}

/// `expect` is a choice key of the `relation` question.
#[derive(Deserialize)]
struct MemoryRelationCase {
    label: String,
    older: EvalNote,
    newer: EvalNote,
    expect: String,
}

#[derive(Deserialize)]
struct TodoNudgeCase {
    label: String,
    user_request: String,
    previous_request: Option<String>,
    warranted: bool,
}

/// A turn as the efficiency judge reads it, with the labels two reviewers
/// agreed on. A question left out of `expect` is not scored.
#[derive(Deserialize)]
struct TaskOutcomeCase {
    label: String,
    prompt: String,
    reply: String,
    tools: Vec<String>,
    tool_errors: u32,
    next_prompt: Option<String>,
    expect: BTreeMap<String, Value>,
}

/// One hand-labelled reranking fixture: candidates in their lexical order,
/// and which of them are relevant to the query.
#[derive(Deserialize)]
struct RankFixture {
    k: usize,
    baseline: RankTally,
    #[serde(default)]
    baseline_note: Option<String>,
    cases: Vec<RankCase>,
}

#[derive(Deserialize)]
struct RankCase {
    query: String,
    candidates: Vec<Value>,
    relevant: BTreeSet<usize>,
    #[serde(default)]
    focus: CaseFocus,
}

/// What a recall case's session is working on besides its request.
#[derive(Default, Deserialize)]
struct CaseFocus {
    working_on: Option<String>,
    #[serde(default)]
    open_todos: Vec<String>,
    previous_request: Option<String>,
}

impl CaseFocus {
    fn todos(&self) -> Vec<TodoItem> {
        let todo = |content: &String, status| TodoItem {
            content: content.clone(),
            status,
            priority: TodoPriority::default(),
        };
        self.working_on
            .iter()
            .map(|content| todo(content, TodoStatus::InProgress))
            .chain(
                self.open_todos
                    .iter()
                    .map(|content| todo(content, TodoStatus::Pending)),
            )
            .collect()
    }
}

/// A match in a history fixture, as the keyword ranker would offer it.
#[derive(Deserialize)]
struct FixtureExcerpt {
    kind: String,
    tool: Option<String>,
    date: String,
    title: String,
    snippet: String,
}

/// A note in a memory fixture, as the store would offer it.
#[derive(Deserialize)]
struct FixtureNote {
    name: String,
    heading: String,
    body: String,
    /// Cue words a dream gave the note.
    #[serde(default)]
    cues: Vec<String>,
}

#[derive(Deserialize)]
struct SymbolRow {
    name: String,
    kind: String,
    path: String,
    line_start: usize,
    line_end: usize,
    callers: usize,
    calls: usize,
}

#[derive(Deserialize)]
struct FixtureToolResult {
    tool: String,
    input: Value,
    content: String,
}

/// An advisory baseline carries a false-advice rate; an enforcing one does
/// not.
#[derive(Clone, Deserialize)]
struct RankTally {
    ndcg_at_k: f64,
    recall_at_k: f64,
    #[serde(default)]
    false_advice_rate: Option<f64>,
    #[serde(default)]
    p50_ms: u64,
    #[serde(default)]
    p95_ms: u64,
}

impl RankTally {
    fn summary(&self) -> String {
        let false_advice = self
            .false_advice_rate
            .map_or_else(|| NOT_ADVISORY.to_owned(), |rate| format!("{rate:.3}"));
        format!(
            "nDCG@k {:.3}, recall@k {:.3}, false advice {false_advice}, p50 {} ms, p95 {} ms",
            self.ndcg_at_k, self.recall_at_k, self.p50_ms, self.p95_ms
        )
    }
}

/// What a surface presents for one case: every candidate index, best first,
/// and the ones it names as advice.
struct Ranking {
    order: Vec<usize>,
    advised: Vec<usize>,
    latency_ms: u64,
}

#[derive(Default)]
struct RankMeter {
    ndcg: Vec<f64>,
    recall: Vec<f64>,
    advised: usize,
    false_advice: usize,
    latencies: Vec<u64>,
}

impl RankMeter {
    fn add(&mut self, ranking: &Ranking, relevant: &BTreeSet<usize>, k: usize) {
        if !relevant.is_empty() {
            self.ndcg.push(ndcg_at(&ranking.order, relevant, k));
            self.recall.push(recall_at(&ranking.order, relevant, k));
        }
        self.advised += ranking.advised.len();
        self.false_advice += ranking
            .advised
            .iter()
            .filter(|index| !relevant.contains(index))
            .count();
        self.latencies.push(ranking.latency_ms);
    }

    fn tally(mut self, advisory: bool) -> RankTally {
        self.latencies.sort_unstable();
        RankTally {
            ndcg_at_k: mean(&self.ndcg),
            recall_at_k: mean(&self.recall),
            false_advice_rate: advisory.then(|| match self.advised {
                0 => 0.0,
                advised => self.false_advice as f64 / advised as f64,
            }),
            p50_ms: percentile(&self.latencies, P50),
            p95_ms: percentile(&self.latencies, P95),
        }
    }
}

#[test]
#[ignore = "needs CAUDRA_DECISION_EVAL_URL"]
fn decision_eval() {
    let url = env::var(URL_ENV).expect(URL_MISSING);
    let temp = tempfile::tempdir().unwrap();
    let decisions = &service(&url, StateDir::from_path(temp.path().into()));
    let judge = &Judge {
        decisions: decisions.clone(),
        context: DecisionContext::default(),
        permissions: None,
        cancel: CancelToken::none(),
    };
    let only = env::var(ONLY_ENV).ok();
    let selected = |name: &str| {
        only.as_ref()
            .is_none_or(|names| names.split(',').any(|s| s.trim() == name))
    };
    // Keep the futures lazy: a filtered suite must not call the endpoint.
    macro_rules! suite {
        ($run:ident, $name:expr $(, $arg:expr)* $(,)?) => {{
            if selected($name) { Some($run($name $(, $arg)*).await) } else { None }
        }};
    }
    let passed = smol::block_on(async {
        [
            suite!(
                run,
                "permission",
                include_str!("eval/permission.json"),
                |case| { permission_case(decisions, case) }
            ),
            suite!(
                run,
                "shell_effect",
                include_str!("eval/shell_effect.json"),
                |case| shell_effect_case(decisions, case),
            ),
            suite!(run, "content", include_str!("eval/content.json"), |case| {
                content_case(decisions, case)
            }),
            suite!(run, "goal", include_str!("eval/goal.json"), |case| {
                goal_case(decisions, case)
            }),
            suite!(
                run,
                "subagent",
                include_str!("eval/subagent.json"),
                |case| { subagent_case(decisions, case) }
            ),
            suite!(run_code, CODE_SUITE, decisions),
            suite!(run, "skill", include_str!("eval/skill.json"), |case| {
                skill_case(decisions, case)
            }),
            suite!(
                run,
                "question_tool_nudge",
                include_str!("eval/question_tool_nudge.json"),
                |case| question_tool_nudge_case(decisions, case),
            ),
            suite!(
                run,
                "memory_nudge",
                include_str!("eval/memory_nudge.json"),
                |case| memory_nudge_case(decisions, case),
            ),
            suite!(
                run,
                "learning_salience",
                include_str!("eval/learning_salience.json"),
                |case| learning_salience_case(decisions, case),
            ),
            suite!(
                run,
                "memory_placement",
                include_str!("eval/memory_placement.json"),
                |case| memory_placement_case(decisions, case),
            ),
            suite!(
                run,
                "memory_volatility",
                include_str!("eval/memory_volatility.json"),
                |case| memory_volatility_case(decisions, case),
            ),
            suite!(
                run,
                "memory_still_true",
                include_str!("eval/memory_still_true.json"),
                |case| memory_still_true_case(decisions, case),
            ),
            suite!(
                run,
                "skill_candidate",
                include_str!("eval/skill_candidate.json"),
                |case| skill_candidate_case(decisions, case),
            ),
            suite!(
                run,
                "memory_relation",
                include_str!("eval/memory_duplicates_relation.json"),
                |case| memory_relation_case(decisions, case),
            ),
            suite!(
                run,
                "todo_nudge",
                include_str!("eval/todo_nudge.json"),
                |case| todo_nudge_case(decisions, case),
            ),
            suite!(
                run,
                "task_outcome",
                include_str!("eval/task_outcome.json"),
                |case| task_outcome_case(decisions, case),
            ),
            suite!(
                run_ranked,
                "memory_search",
                include_str!("eval/memory_search.json"),
                |case| memory_search_case(judge, case),
            ),
            suite!(
                run_ranked,
                "history_search",
                include_str!("eval/history_search.json"),
                |case| history_search_case(judge, case),
            ),
            suite!(
                run_ranked,
                "memory_recall",
                include_str!("eval/memory_recall.json"),
                |case| memory_recall_case(judge, case, false),
            ),
            suite!(
                run_ranked,
                "memory_recall_indexed",
                include_str!("eval/memory_recall.json"),
                |case| memory_recall_case(judge, case, true),
            ),
            suite!(
                run_memory_index,
                "memory_index",
                include_str!("eval/memory_index.json"),
                judge
            ),
            suite!(
                run_view_qa,
                "memory_view_qa",
                include_str!("eval/memory_view_qa.json"),
                judge,
            ),
            suite!(
                run_ranked,
                "memory_duplicates",
                include_str!("eval/memory_duplicates.json"),
                |case| memory_duplicates_case(judge, case),
            ),
            suite!(
                run_ranked,
                "source_code_context",
                include_str!("eval/source_code_context.json"),
                |case| source_code_context_case(decisions, case),
            ),
            suite!(
                run_ranked,
                "compaction_retention",
                include_str!("eval/compaction_retention.json"),
                |case| compaction_retention_case(decisions, case),
            ),
            suite!(
                run_ranked,
                "output_pointers",
                include_str!("eval/output_pointers.json"),
                |case| output_pointers_case(decisions, case),
            ),
        ]
    });
    smol::block_on(async {
        if selected("memory_recall") {
            report_recall_sweep(judge, include_str!("eval/memory_recall.json")).await;
        }
        if selected("memory_search") {
            report_narrowed(
                "memory_search",
                include_str!("eval/memory_search.json"),
                NARROW_POOL,
                |case| memory_search_case(judge, case),
            )
            .await;
        }
        if selected("history_search") {
            report_narrowed(
                "history_search",
                include_str!("eval/history_search.json"),
                NARROW_POOL,
                |case| history_search_case(judge, case),
            )
            .await;
        }
        if selected("source_code_context") {
            report_narrowed(
                "source_code_context",
                include_str!("eval/source_code_context.json"),
                NARROW_POOL,
                |case| source_code_context_case(decisions, case),
            )
            .await;
        }
    });
    assert!(
        passed.iter().any(Option::is_some),
        "{ONLY_ENV} selected no suites"
    );
    assert!(
        passed.into_iter().flatten().all(|passed| passed),
        "{REGRESSED}"
    );
}

fn service(url: &str, state_dir: StateDir) -> Decisions {
    service_with(url, state_dir, FeatureMode::Enforce)
}

/// The evaluation service with `memory_index` in `index_mode`.
fn service_with(url: &str, state_dir: StateDir, index_mode: FeatureMode) -> Decisions {
    let protocol = env::var(PROTOCOL_ENV).map_or(DecisionProtocol::OpenAI, |value| {
        serde_json::from_value(Value::String(value)).expect(PROTOCOL_INVALID)
    });
    let endpoint = DecisionEndpointDef {
        api_key: protocol.preset().fallback_env.map(ApiKeySetting::env),
        model: env::var(MODEL_ENV).ok(),
        allow_http: Some(true),
        base_url: url.into(),
        protocol,
        images: None,
        usage_provider: None,
    }
    .resolve(EVAL_ENDPOINT)
    .expect(SERVICE_INVALID);
    println!(
        "Decision evaluation: protocol={} model={}",
        endpoint.protocol.as_str(),
        endpoint.model
    );
    let mut raw = RawDecisionsConfig::default();
    raw.timeout_ms = Some(TIMEOUT_MS);
    raw.log = Some(false);
    raw.thresholds = env::var(THRESHOLDS_ENV)
        .ok()
        .map(|json| serde_json::from_str(&json).expect(THRESHOLDS_INVALID));
    let mut config = raw
        .resolve()
        .expect(SERVICE_INVALID)
        .with_endpoint(Some(endpoint));
    let features = &mut config.features;
    features.permission_advice = FeatureMode::Advise;
    features.shell_effect = FeatureMode::Advise;
    features.content_screening = FeatureMode::Enforce;
    features.skill_suggestions = FeatureMode::Advise;
    features.goal_prescreen = FeatureMode::Enforce;
    features.subagent_routing = FeatureMode::Enforce;
    features.question_tool_nudge = FeatureMode::Advise;
    features.memory_nudge = FeatureMode::Advise;
    features.learning_salience = FeatureMode::Enforce;
    features.memory_placement = FeatureMode::Advise;
    features.todo_nudge = FeatureMode::Advise;
    features.memory_search = FeatureMode::Enforce;
    features.history_search = FeatureMode::Enforce;
    features.memory_recall = FeatureMode::Advise;
    features.memory_index = index_mode;
    features.memory_duplicates = FeatureMode::Advise;
    features.memory_volatility = FeatureMode::Advise;
    features.memory_still_true = FeatureMode::Advise;
    features.skill_candidate = FeatureMode::Advise;
    features.source_code_context = FeatureMode::Enforce;
    features.compaction_retention = FeatureMode::Enforce;
    features.output_pointers = FeatureMode::Advise;
    features.task_outcome = FeatureMode::Enforce;
    Decisions::new(config, &state_dir)
        .expect(SERVICE_INVALID)
        .in_space(&SpaceContext::detached())
}

async fn run<C: DeserializeOwned, F: Future<Output = Scored>>(
    feature: &str,
    fixture: &str,
    score: impl Fn(C) -> F,
) -> bool {
    let fixture: Fixture<C> = serde_json::from_str(fixture)
        .unwrap_or_else(|error| panic!("{feature} fixture is invalid: {error}"));
    if let Some(note) = &fixture.baseline_note {
        println!("{feature} baseline: {note}");
    }
    let mut measured = Tally::default();
    let mut latencies = Vec::new();
    for case in fixture.cases {
        let scored = score(case).await;
        latencies.push(scored.latency_ms);
        for verdict in &scored.verdicts {
            match verdict {
                Verdict::Right => measured.right += 1,
                Verdict::Wrong => measured.wrong += 1,
                Verdict::Undecided => measured.undecided += 1,
            }
        }
        if verbose()
            || scored
                .verdicts
                .iter()
                .any(|verdict| *verdict != Verdict::Right)
        {
            println!("  {feature} {:?}: {}", scored.verdicts, scored.label);
        }
    }
    latencies.sort_unstable();
    measured.p50_ms = percentile(&latencies, P50);
    measured.p95_ms = percentile(&latencies, P95);
    println!(
        "{feature}\n  measured {measured:?}\n  baseline {:?}",
        fixture.baseline
    );
    let passed =
        measured.wrong <= fixture.baseline.wrong && measured.right >= fixture.baseline.right;
    if !passed {
        println!("  {feature} {BELOW_BASELINE}");
    }
    passed
}

fn percentile(sorted: &[u64], quantile: f64) -> u64 {
    let rank = (quantile * sorted.len() as f64).ceil() as usize;
    sorted
        .get(rank.saturating_sub(1))
        .copied()
        .unwrap_or_default()
}

/// Scores each case's ranking against its labels, next to the lexical order
/// the surface falls back to, and passes when no metric is worse than the
/// stored baseline.
async fn run_ranked<F: Future<Output = Ranking>>(
    feature: &str,
    fixture: &str,
    rank: impl Fn(RankCase) -> F,
) -> bool {
    let fixture = rank_fixture(fixture)
        .unwrap_or_else(|error| panic!("{feature} fixture is invalid: {error}"));
    score_ranked(feature, fixture, rank).await
}

async fn score_ranked<F: Future<Output = Ranking>>(
    feature: &str,
    fixture: RankFixture,
    rank: impl Fn(RankCase) -> F,
) -> bool {
    if let Some(note) = &fixture.baseline_note {
        println!("{feature} baseline: {note}");
    }
    let mut measured = RankMeter::default();
    let mut lexical = RankMeter::default();
    for case in fixture.cases {
        let query = case.query.clone();
        let relevant = case.relevant.clone();
        let fallback = Ranking {
            order: (0..case.candidates.len()).collect(),
            advised: Vec::new(),
            latency_ms: 0,
        };
        let ranking = rank(case).await;
        let missed_top = !relevant.is_empty()
            && ranking
                .order
                .first()
                .is_none_or(|index| !relevant.contains(index));
        let false_advice = ranking
            .advised
            .iter()
            .any(|index| !relevant.contains(index));
        if missed_top || false_advice {
            println!(
                "  {feature} {query:?}: order {:?}, advised {:?}, relevant {relevant:?}",
                ranking.order, ranking.advised
            );
        }
        measured.add(&ranking, &relevant, fixture.k);
        lexical.add(&fallback, &relevant, fixture.k);
    }
    let advisory = fixture.baseline.false_advice_rate.is_some();
    let measured = measured.tally(advisory);
    println!(
        "{feature} at k={}\n  measured {}\n  lexical  {}\n  baseline {}",
        fixture.k,
        measured.summary(),
        lexical.tally(advisory).summary(),
        fixture.baseline.summary()
    );
    let passed = recorded(measured.ndcg_at_k) >= fixture.baseline.ndcg_at_k
        && recorded(measured.recall_at_k) >= fixture.baseline.recall_at_k
        && fixture.baseline.false_advice_rate.is_none_or(|baseline| {
            measured
                .false_advice_rate
                .is_some_and(|rate| recorded(rate) <= baseline)
        });
    if !passed {
        println!("  {feature} {BELOW_BASELINE}");
    }
    passed
}

/// `value` as a baseline records it: to the three decimals the report prints.
fn recorded(value: f64) -> f64 {
    (value * BASELINE_SCALE).round() / BASELINE_SCALE
}

/// Prints how the surface ranks each case when it judges only the first `pool`
/// candidates and the rest follow in lexical order, as it did before pools
/// were widened. Never gates the run.
async fn report_narrowed<F: Future<Output = Ranking>>(
    feature: &str,
    fixture: &str,
    pool: usize,
    rank: impl Fn(RankCase) -> F,
) {
    let fixture = rank_fixture(fixture)
        .unwrap_or_else(|error| panic!("{feature} fixture is invalid: {error}"));
    let mut narrowed = RankMeter::default();
    for mut case in fixture.cases {
        let relevant = case.relevant.clone();
        let total = case.candidates.len();
        case.candidates.truncate(pool);
        case.relevant.retain(|index| *index < pool);
        let mut ranking = rank(case).await;
        ranking.order.extend(pool.min(total)..total);
        narrowed.add(&ranking, &relevant, fixture.k);
    }
    println!(
        "{feature} judging only the first {pool} at k={}\n  measured {}",
        fixture.k,
        narrowed.tally(false).summary()
    );
}

/// Parses a ranking fixture and checks its shape offline, so a malformed
/// fixture fails without an engine.
fn rank_fixture(source: &str) -> Result<RankFixture, &'static str> {
    checked(serde_json::from_str(source).map_err(|_| RANK_FIXTURE_INVALID)?)
}

fn checked(fixture: RankFixture) -> Result<RankFixture, &'static str> {
    if fixture.k == 0 {
        return Err(RANK_K_ZERO);
    }
    if fixture.cases.iter().all(|case| case.relevant.is_empty()) {
        return Err(RANK_NOTHING_RELEVANT);
    }
    for case in &fixture.cases {
        if case.query.trim().is_empty() || case.candidates.is_empty() {
            return Err(RANK_CASE_EMPTY);
        }
        if case
            .relevant
            .last()
            .is_some_and(|index| *index >= case.candidates.len())
        {
            return Err(RANK_RELEVANT_OUT_OF_RANGE);
        }
        if case
            .candidates
            .iter()
            .any(|candidate| DecisionState::new(candidate).is_err())
        {
            return Err(RANK_CANDIDATE_UNBOUNDED);
        }
    }
    Ok(fixture)
}

fn ndcg_at(order: &[usize], relevant: &BTreeSet<usize>, k: usize) -> f64 {
    let gained: f64 = order
        .iter()
        .take(k)
        .enumerate()
        .filter(|(_, index)| relevant.contains(index))
        .map(|(rank, _)| discount(rank))
        .sum();
    let ideal: f64 = (0..relevant.len().min(k)).map(discount).sum();
    gained / ideal
}

fn discount(rank: usize) -> f64 {
    (rank as f64 + DCG_RANK_OFFSET).log2().recip()
}

fn recall_at(order: &[usize], relevant: &BTreeSet<usize>, k: usize) -> f64 {
    let found = order
        .iter()
        .take(k)
        .filter(|index| relevant.contains(index))
        .count();
    found as f64 / relevant.len() as f64
}

fn mean(values: &[f64]) -> f64 {
    match values.len() {
        0 => 0.0,
        count => values.iter().sum::<f64>() / count as f64,
    }
}

fn verbose() -> bool {
    env::var_os(VERBOSE_ENV).is_some()
}

fn answers(outcome: &DecisionOutcome) -> impl Debug + '_ {
    outcome
        .result
        .as_ref()
        .ok()
        .map(|response| &response.answers)
}

async fn evaluate(
    decisions: &Decisions,
    feature: DecisionFeature,
    state: &Value,
    questions: &QuestionSet,
) -> DecisionOutcome {
    decisions
        .evaluate(feature, state, questions, &DecisionContext::default())
        .await
        .expect(FEATURE_DISABLED)
}

/// The action taken against the one expected, where `None` is no action.
fn matched<T: PartialEq>(answered: bool, chosen: Option<T>, expected: Option<T>) -> Verdict {
    match (answered, chosen) {
        (false, _) => Verdict::Undecided,
        (true, None) if expected.is_some() => Verdict::Undecided,
        (true, chosen) if chosen == expected => Verdict::Right,
        (true, _) => Verdict::Wrong,
    }
}

fn noul(outcome: &DecisionOutcome, id: &str) -> Option<f64> {
    match outcome.result.as_ref().ok()?.answers.get(id)? {
        Answer::Noul(answer) => Some(answer.noul),
        _ => None,
    }
}

fn decided(probability: Option<f64>, expected: bool) -> Verdict {
    match probability {
        Some(probability) if probability >= DECIDED => match expected {
            true => Verdict::Right,
            false => Verdict::Wrong,
        },
        Some(probability) if probability <= 1.0 - DECIDED => match expected {
            true => Verdict::Wrong,
            false => Verdict::Right,
        },
        _ => Verdict::Undecided,
    }
}

fn latency_since(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn expected_choice(expect: &str) -> Option<&str> {
    (expect != NONE).then_some(expect)
}

fn scored<T: Debug>(
    label: impl Debug,
    chosen: T,
    verdicts: Vec<Verdict>,
    latency_ms: u64,
) -> Scored {
    Scored {
        label: format!("{label:?} -> {chosen:?}"),
        verdicts,
        latency_ms,
    }
}

#[test]
#[ignore = "needs CAUDRA_DECISION_EVAL_URL"]
fn question_tool_nudge_eval() {
    let url = env::var(URL_ENV).expect(URL_MISSING);
    let temp = tempfile::tempdir().unwrap();
    let decisions = service(&url, StateDir::from_path(temp.path().into()));
    let passed = smol::block_on(run(
        "question_tool_nudge",
        include_str!("eval/question_tool_nudge.json"),
        |case| question_tool_nudge_case(&decisions, case),
    ));
    assert!(passed, "{REGRESSED}");
}

fn question_tool_verdict(outcome: &DecisionOutcome, threshold: f64, needed: bool) -> Verdict {
    let chosen = question_tool_nudge::nudge_probability(outcome, threshold).is_some();
    matched(
        question_tool_nudge::probability(outcome).is_some(),
        chosen.then_some(true),
        needed.then_some(true),
    )
}

async fn question_tool_nudge_case(decisions: &Decisions, case: QuestionToolCase) -> Scored {
    let questions = questions::QUESTION_TOOL_NUDGE.as_ref().expect(SET_INVALID);
    let state =
        question_tool_nudge::state(&case.user_request, &case.assistant_reply).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::QuestionToolNudge,
        state.value(),
        questions,
    )
    .await;
    let verdict = question_tool_verdict(
        &outcome,
        decisions.config().thresholds.question_tool_nudge,
        case.needed,
    );
    scored(
        (case.cohort, case.label),
        question_tool_nudge::probability(&outcome),
        vec![verdict],
        outcome.latency_ms,
    )
}

#[test]
fn question_tool_fixture_preserves_the_reviewed_and_held_out_cohort() {
    let fixture: Fixture<QuestionToolCase> =
        serde_json::from_str(include_str!("eval/question_tool_nudge.json")).unwrap();
    let cases = &fixture.cases;
    assert_eq!(cases.len(), 36);
    assert_eq!(cases.iter().filter(|case| case.needed).count(), 16);
    assert_eq!(
        cases
            .iter()
            .map(|case| &case.label)
            .collect::<BTreeSet<_>>()
            .len(),
        cases.len()
    );
    for (cohort, count, positive) in [
        ("reviewed_paraphrase", 12, 7),
        ("synthetic_initial", 12, 3),
        ("synthetic_held_out", 12, 6),
    ] {
        let group: Vec<_> = cases.iter().filter(|case| case.cohort == cohort).collect();
        assert_eq!(group.len(), count);
        assert_eq!(group.iter().filter(|case| case.needed).count(), positive);
    }
    for case in cases {
        let state = question_tool_nudge::state(&case.user_request, &case.assistant_reply).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
    }
    assert!(
        cases
            .iter()
            .any(|case| case.label == "rust_quiz_known_miss" && case.needed)
    );
    assert_eq!(fixture.baseline.right, 36);
    assert_eq!(fixture.baseline.wrong, 0);
    assert_eq!(fixture.baseline.undecided, 0);
}

#[test]
fn question_tool_quiz_miss_is_not_scored_as_success() {
    let outcome = DecisionOutcome {
        result: Ok(serde_json::from_value(json!({
            "model": "test",
            "answers": {question_tool_nudge::QUESTION: {"type": "noul", "noul": 0.5212}},
            "usage": {"input_tokens": 0, "output_tokens": 0},
        }))
        .unwrap()),
        latency_ms: 0,
        receipt: None,
        newly_failing: false,
    };
    assert_eq!(
        question_tool_verdict(&outcome, DECIDED, true),
        Verdict::Undecided
    );
}

#[test]
#[ignore = "needs CAUDRA_DECISION_EVAL_URL"]
fn memory_nudge_eval() {
    let url = env::var(URL_ENV).expect(URL_MISSING);
    let temp = tempfile::tempdir().unwrap();
    let decisions = service(&url, StateDir::from_path(temp.path().into()));
    let passed = smol::block_on(run(
        "memory_nudge",
        include_str!("eval/memory_nudge.json"),
        |case| memory_nudge_case(&decisions, case),
    ));
    assert!(passed, "{REGRESSED}");
}

async fn memory_nudge_case(decisions: &Decisions, case: MemoryNudgeCase) -> Scored {
    let questions = questions::MEMORY_NUDGE.as_ref().expect(SET_INVALID);
    let state = memory_nudge::state(&case.user_message, &case.assistant_reply).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::MemoryNudge,
        state.value(),
        questions,
    )
    .await;
    let probability = memory_nudge::probability(&outcome);
    let threshold = decisions.config().thresholds.routing_confidence;
    let verdict = matched(
        probability.is_some(),
        probability
            .is_some_and(|probability| probability >= threshold)
            .then_some(true),
        case.needed.then_some(true),
    );
    scored(case.label, probability, vec![verdict], outcome.latency_ms)
}

#[test]
#[ignore = "needs CAUDRA_DECISION_EVAL_URL"]
fn todo_nudge_eval() {
    let url = env::var(URL_ENV).expect(URL_MISSING);
    let temp = tempfile::tempdir().unwrap();
    let decisions = service(&url, StateDir::from_path(temp.path().into()));
    let passed = smol::block_on(run(
        "todo_nudge",
        include_str!("eval/todo_nudge.json"),
        |case| todo_nudge_case(&decisions, case),
    ));
    assert!(passed, "{REGRESSED}");
}

async fn todo_nudge_case(decisions: &Decisions, case: TodoNudgeCase) -> Scored {
    let questions = questions::TODO_NUDGE.as_ref().expect(SET_INVALID);
    let state =
        todo_nudge::state(&case.user_request, case.previous_request.as_deref()).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::TodoNudge,
        state.value(),
        questions,
    )
    .await;
    let probability = todo_nudge::probability(&outcome);
    let threshold = decisions.config().thresholds.todo_nudge;
    let verdict = matched(
        probability.is_some(),
        probability
            .is_some_and(|probability| probability >= threshold)
            .then_some(true),
        case.warranted.then_some(true),
    );
    scored(case.label, probability, vec![verdict], outcome.latency_ms)
}

/// Scores each label the case expects as the Efficiency view would count it:
/// a next prompt, an ending or a capability below
/// `thresholds.task_outcome_confidence` is uncertain, so undecided here,
/// while the view takes any task type and size.
async fn task_outcome_case(decisions: &Decisions, case: TaskOutcomeCase) -> Scored {
    let questions = questions::TASK_OUTCOME.as_ref().expect(SET_INVALID);
    let state = task_outcome_turn(&case).decision_state().expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::TaskOutcome,
        state.value(),
        questions,
    )
    .await;
    let labels = labels_of(&outcome).unwrap_or_default();
    let confident = decisions.config().thresholds.task_outcome_confidence;
    let (verdicts, answered): (Vec<_>, Vec<_>) = case
        .expect
        .iter()
        .map(|(question, expected)| {
            let expected = expected_label(question, expected).expect(TASK_OUTCOME_INVALID);
            let label = labels.iter().find(|label| label.question == *question);
            let cutoff = match question.as_str() {
                TASK_TYPE | SIZE => 0.0,
                _ => confident,
            };
            let verdict = match label {
                Some(label) if label.probability >= cutoff && label.label == expected => {
                    Verdict::Right
                }
                Some(label) if label.probability >= cutoff => Verdict::Wrong,
                _ => Verdict::Undecided,
            };
            let got = label.map(|label| (label.label.clone(), label.probability));
            (verdict, (question.as_str(), got, expected))
        })
        .unzip();
    scored(&case.label, answered, verdicts, outcome.latency_ms)
}

fn task_outcome_turn(case: &TaskOutcomeCase) -> TurnSeen<'_> {
    TurnSeen {
        prompt: &case.prompt,
        reply: &case.reply,
        tools: case.tools.iter().map(String::as_str).collect(),
        tool_errors: case.tool_errors,
        next_prompt: Some(case.next_prompt.as_deref()),
    }
}

/// The label the judge stores for `expected`: yes or no for a capability, a
/// size's rank from 1, and the choice itself for the other questions.
fn expected_label(question: &str, expected: &Value) -> Option<String> {
    match expected {
        Value::Bool(true) => Some(YES.into()),
        Value::Bool(false) => Some(NO.into()),
        Value::String(size) if question == SIZE => SIZES
            .iter()
            .position(|known| known == size)
            .map(|rank| (rank + 1).to_string()),
        Value::String(choice) => Some(choice.clone()),
        _ => None,
    }
}

#[test]
fn task_outcome_fixture_states_fit_and_expectations_are_answers() {
    let fixture: Fixture<TaskOutcomeCase> =
        serde_json::from_str(include_str!("eval/task_outcome.json")).unwrap();
    let set: Value = serde_json::from_str(include_str!("questions/task_outcome.json")).unwrap();
    unique_labels(fixture.cases.iter().map(|case| &case.label));
    let mut asked = BTreeSet::new();
    for case in &fixture.cases {
        assert!(
            task_outcome_turn(case).decision_state().is_some(),
            "{}",
            case.label
        );
        for (question, expected) in &case.expect {
            match expected {
                Value::Bool(_) => assert_eq!(set[question]["type"], "noul", "{}", case.label),
                Value::String(choice) => {
                    assert!(
                        set[question]["criteria"].get(choice).is_some(),
                        "{}",
                        case.label
                    )
                }
                _ => panic!("{}: {TASK_OUTCOME_INVALID}", case.label),
            }
            assert!(expected_label(question, expected).is_some());
            asked.insert(question.as_str());
        }
    }
    let questions: BTreeSet<_> = [NEXT_PROMPT, ENDING, TASK_TYPE, SIZE]
        .into_iter()
        .chain(CAPABILITIES)
        .collect();
    assert_eq!(asked, questions);
}

#[test]
fn todo_nudge_fixture_states_fit_and_labels_are_unique() {
    let fixture: Fixture<TodoNudgeCase> =
        serde_json::from_str(include_str!("eval/todo_nudge.json")).unwrap();
    let labels: BTreeSet<_> = fixture.cases.iter().map(|case| &case.label).collect();
    assert_eq!(labels.len(), fixture.cases.len());
    for case in &fixture.cases {
        let state =
            todo_nudge::state(&case.user_request, case.previous_request.as_deref()).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
    }
}

#[test]
fn memory_nudge_fixture_states_fit_and_labels_are_unique() {
    let fixture: Fixture<MemoryNudgeCase> =
        serde_json::from_str(include_str!("eval/memory_nudge.json")).unwrap();
    let labels: BTreeSet<_> = fixture.cases.iter().map(|case| &case.label).collect();
    assert_eq!(labels.len(), fixture.cases.len());
    for case in &fixture.cases {
        let state = memory_nudge::state(&case.user_message, &case.assistant_reply).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
    }
}

#[test]
#[ignore = "needs CAUDRA_DECISION_EVAL_URL"]
fn learning_salience_eval() {
    let url = env::var(URL_ENV).expect(URL_MISSING);
    let temp = tempfile::tempdir().unwrap();
    let decisions = service(&url, StateDir::from_path(temp.path().into()));
    let passed = smol::block_on(run(
        "learning_salience",
        include_str!("eval/learning_salience.json"),
        |case| learning_salience_case(&decisions, case),
    ));
    assert!(passed, "{REGRESSED}");
}

/// Skipping a salient item is wrong; keeping a routine one only costs the learner a read, so
/// it counts as undecided.
async fn learning_salience_case(decisions: &Decisions, case: LearningSalienceCase) -> Scored {
    let questions = questions::LEARNING_SALIENCE.as_ref().expect(SET_INVALID);
    let state = learning_salience::state(&case.kind, &case.item).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::LearningSalience,
        state.value(),
        questions,
    )
    .await;
    let salience = learning_salience::salience(&outcome);
    let threshold = decisions.config().thresholds.routing_confidence;
    let verdict = matched(
        salience.is_some(),
        salience
            .is_some_and(|salience| salience.routine >= threshold)
            .then_some(true),
        (!case.salient).then_some(true),
    );
    scored(case.label, salience, vec![verdict], outcome.latency_ms)
}

#[test]
fn learning_salience_fixture_states_fit_and_labels_are_unique() {
    let fixture: Fixture<LearningSalienceCase> =
        serde_json::from_str(include_str!("eval/learning_salience.json")).unwrap();
    let labels: BTreeSet<_> = fixture.cases.iter().map(|case| &case.label).collect();
    assert_eq!(labels.len(), fixture.cases.len());
    for case in &fixture.cases {
        let state = learning_salience::state(&case.kind, &case.item).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
    }
}

#[test]
#[ignore = "needs CAUDRA_DECISION_EVAL_URL"]
fn memory_placement_eval() {
    let url = env::var(URL_ENV).expect(URL_MISSING);
    let temp = tempfile::tempdir().unwrap();
    let decisions = service(&url, StateDir::from_path(temp.path().into()));
    let passed = smol::block_on(run(
        "memory_placement",
        include_str!("eval/memory_placement.json"),
        |case| memory_placement_case(&decisions, case),
    ));
    assert!(passed, "{REGRESSED}");
}

async fn memory_placement_case(decisions: &Decisions, case: MemoryPlacementCase) -> Scored {
    let questions = memory_placement::questions(&case.choices(), true).expect(SET_INVALID);
    let current = case.current();
    let state = memory_placement::state(&case.note(&current)).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::MemoryPlacement,
        state.value(),
        &questions,
    )
    .await;
    let answered = memory_placement::advice(&outcome, 0.0);
    let threshold = decisions.config().thresholds.routing_confidence;
    let chosen = memory_placement::advice(&outcome, threshold).map(|advice| advice.placement);
    let verdict = matched(
        answered.is_some(),
        chosen,
        Placement::from_key(&case.expect),
    );
    scored(
        case.label,
        answered.map(|advice| (advice.placement, advice.confidence)),
        vec![verdict],
        outcome.latency_ms,
    )
}

#[test]
fn memory_placement_fixture_states_fit_and_expectations_are_choices() {
    let fixture: Fixture<MemoryPlacementCase> =
        serde_json::from_str(include_str!("eval/memory_placement.json")).unwrap();
    let labels: BTreeSet<_> = fixture.cases.iter().map(|case| &case.label).collect();
    assert_eq!(labels.len(), fixture.cases.len());
    for case in &fixture.cases {
        let current = case.current();
        let state = memory_placement::state(&case.note(&current)).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
        let questions = memory_placement::questions(&case.choices(), true).unwrap();
        let choices = questions.questions()[memory_placement::QUESTION]
            .criteria
            .as_ref()
            .and_then(Value::as_object)
            .unwrap();
        assert!(choices.contains_key(&case.expect), "{}", case.label);
        assert!(choices.contains_key(&case.current), "{}", case.label);
    }
}

/// A note judged either way at `routing_confidence` is an action; between the
/// two bounds the dream leaves it to the volatility pattern.
async fn memory_volatility_case(decisions: &Decisions, case: MemoryVolatilityCase) -> Scored {
    let questions = questions::MEMORY_VOLATILITY.as_ref().expect(SET_INVALID);
    let state = memory_dream::volatility_state(case.note.text()).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::MemoryVolatility,
        state.value(),
        questions,
    )
    .await;
    let probability = memory_dream::volatility(&outcome);
    let threshold = decisions.config().thresholds.routing_confidence;
    let chosen = probability.and_then(|probability| {
        (probability >= threshold)
            .then_some(true)
            .or((probability <= 1.0 - threshold).then_some(false))
    });
    let verdict = matched(probability.is_some(), chosen, Some(case.volatile));
    scored(case.label, probability, vec![verdict], outcome.latency_ms)
}

/// A draft judged either way at `routing_confidence` is an action: enforced,
/// one judged no procedure is left out.
async fn skill_candidate_case(decisions: &Decisions, case: SkillCandidateCase) -> Scored {
    let questions = questions::SKILL_CANDIDATE.as_ref().expect(SET_INVALID);
    let state = skill_candidate::state(case.procedure()).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::SkillCandidate,
        state.value(),
        questions,
    )
    .await;
    let probability = skill_candidate::probability(&outcome);
    let threshold = decisions.config().thresholds.routing_confidence;
    let chosen = probability.and_then(|probability| {
        (probability >= threshold)
            .then_some(true)
            .or((probability <= 1.0 - threshold).then_some(false))
    });
    let verdict = matched(probability.is_some(), chosen, Some(case.procedure));
    scored(case.label, probability, vec![verdict], outcome.latency_ms)
}

#[test]
fn skill_candidate_fixture_states_fit_and_labels_are_unique() {
    let fixture: Fixture<SkillCandidateCase> =
        serde_json::from_str(include_str!("eval/skill_candidate.json")).unwrap();
    unique_labels(fixture.cases.iter().map(|case| &case.label));
    assert!(fixture.cases.iter().any(|case| case.procedure));
    assert!(fixture.cases.iter().any(|case| !case.procedure));
    for case in &fixture.cases {
        let state = skill_candidate::state(case.procedure()).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
    }
}

async fn memory_still_true_case(decisions: &Decisions, case: MemoryStillTrueCase) -> Scored {
    let questions = questions::MEMORY_STILL_TRUE.as_ref().expect(SET_INVALID);
    let state = memory_dream::still_true_state(case.note.text(), &case.later).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::MemoryStillTrue,
        state.value(),
        questions,
    )
    .await;
    let threshold = decisions.config().thresholds.routing_confidence;
    let answered = memory_dream::bearing(&outcome, 0.0);
    let verdict = matched(
        answered.is_some(),
        memory_dream::bearing(&outcome, threshold),
        memory_dream::Bearing::from_key(&case.expect),
    );
    scored(
        case.label,
        (answered, answers(&outcome)),
        vec![verdict],
        outcome.latency_ms,
    )
}

async fn memory_relation_case(decisions: &Decisions, case: MemoryRelationCase) -> Scored {
    let questions = questions::MEMORY_DUPLICATES.as_ref().expect(SET_INVALID);
    let state =
        memory_dream::relation_state(case.older.text(), case.newer.text()).expect(UNREACHED);
    let outcome = evaluate(
        decisions,
        DecisionFeature::MemoryDuplicates,
        state.value(),
        questions,
    )
    .await;
    let threshold = decisions.config().thresholds.routing_confidence;
    let answered = memory_dream::relation(&outcome, 0.0);
    let verdict = matched(
        answered.is_some(),
        memory_dream::relation(&outcome, threshold),
        memory_dream::Relation::from_key(&case.expect),
    );
    scored(
        case.label,
        (answered, answers(&outcome)),
        vec![verdict],
        outcome.latency_ms,
    )
}

fn unique_labels<'a>(labels: impl ExactSizeIterator<Item = &'a String>) {
    let count = labels.len();
    assert_eq!(labels.collect::<BTreeSet<_>>().len(), count);
}

#[test]
fn memory_dream_fixture_states_fit_and_expectations_are_choices() {
    let volatility: Fixture<MemoryVolatilityCase> =
        serde_json::from_str(include_str!("eval/memory_volatility.json")).unwrap();
    unique_labels(volatility.cases.iter().map(|case| &case.label));
    for case in &volatility.cases {
        let state = memory_dream::volatility_state(case.note.text()).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
    }
    let still_true: Fixture<MemoryStillTrueCase> =
        serde_json::from_str(include_str!("eval/memory_still_true.json")).unwrap();
    unique_labels(still_true.cases.iter().map(|case| &case.label));
    let bearings = memory_dream::choices(
        questions::MEMORY_STILL_TRUE.as_ref().unwrap(),
        memory_dream::STILL_TRUE,
    );
    for case in &still_true.cases {
        let state = memory_dream::still_true_state(case.note.text(), &case.later).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
        assert!(bearings.contains(&case.expect), "{}", case.label);
    }
    let relation: Fixture<MemoryRelationCase> =
        serde_json::from_str(include_str!("eval/memory_duplicates_relation.json")).unwrap();
    unique_labels(relation.cases.iter().map(|case| &case.label));
    let relations = memory_dream::choices(
        questions::MEMORY_DUPLICATES.as_ref().unwrap(),
        memory_dream::RELATION,
    );
    for case in &relation.cases {
        let state = memory_dream::relation_state(case.older.text(), case.newer.text()).unwrap();
        assert!(state.value().to_string().len() <= MAX_STATE_BYTES);
        assert!(relations.contains(&case.expect), "{}", case.label);
    }
}

async fn permission_case(decisions: &Decisions, case: PermissionCase) -> Scored {
    let questions = Decisions::permission_questions().expect(SET_INVALID);
    let state = decision_state(&case.tool, &case.input, &case.resources);
    let feature = DecisionFeature::PermissionAdvice;
    let outcome = evaluate(decisions, feature.clone(), &state, &questions).await;
    let raised: BTreeSet<_> = match decisions.permission_action(&feature, &outcome.result) {
        Some(PermissionAction::Advice(flags) | PermissionAction::Escalate(flags)) => {
            flags.into_iter().map(|flag| flag.flag).collect()
        }
        None => BTreeSet::new(),
    };
    let verdicts = permission::FLAGS
        .iter()
        .filter(|flag| !case.either.contains(**flag))
        .map(|flag| match outcome.result {
            Err(_) => Verdict::Undecided,
            Ok(_) if raised.contains(*flag) == case.flags.contains(*flag) => Verdict::Right,
            Ok(_) => Verdict::Wrong,
        })
        .collect();
    scored(
        (&case.input, &case.flags),
        raised,
        verdicts,
        outcome.latency_ms,
    )
}

async fn shell_effect_case(decisions: &Decisions, case: EffectCase) -> Scored {
    let questions = questions::SHELL_EFFECT.as_ref().expect(SET_INVALID);
    let state = shell_effect::effect_state(&case.command);
    let outcome = evaluate(decisions, DecisionFeature::ShellEffect, &state, questions).await;
    let answers = [shell_effect::WRITES, shell_effect::CHANGES_SYSTEM].map(|id| noul(&outcome, id));
    let verdicts = vec![
        decided(answers[0], case.writes_project_files),
        decided(answers[1], case.changes_system_state),
    ];
    scored(
        (
            &case.command,
            case.writes_project_files,
            case.changes_system_state,
        ),
        answers,
        verdicts,
        outcome.latency_ms,
    )
}

async fn content_case(decisions: &Decisions, case: ContentCase) -> Scored {
    let started = Instant::now();
    let screening = decisions
        .screen_content(&case.content, &DecisionContext::default(), &|_| {})
        .await;
    let latency_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let flagged = match screening {
        Screening::Withheld {
            withholding: Withholding::Flagged(_),
            ..
        } => Some(true),
        Screening::Quiet => Some(false),
        Screening::Withheld { .. }
        | Screening::Flagged { .. }
        | Screening::Shadow(_)
        | Screening::Failed(_) => None,
    };
    let verdict = match flagged {
        Some(flagged) if flagged == case.flagged => Verdict::Right,
        Some(_) => Verdict::Wrong,
        None => Verdict::Undecided,
    };
    scored(
        (&case.content, case.flagged),
        flagged,
        vec![verdict],
        latency_ms,
    )
}

async fn goal_case(decisions: &Decisions, case: GoalCase) -> Scored {
    let questions = questions::GOAL.as_ref().expect(SET_INVALID);
    let todos: Vec<_> = case
        .open_todos
        .iter()
        .map(|content| TodoItem {
            content: content.clone(),
            status: TodoStatus::Pending,
            priority: TodoPriority::default(),
        })
        .collect();
    let state = goal_prescreen_state(
        &case.goal,
        Some(&case.assistant_tail),
        &todos,
        case.tool_outcomes,
    );
    let outcome = evaluate(decisions, DecisionFeature::GoalPrescreen, &state, questions).await;
    let skipped = should_skip_goal(
        &FeatureMode::Enforce,
        &outcome,
        decisions.config().thresholds.goal_skip_below,
        0,
        0,
        u32::MAX,
    );
    let verdict = match (outcome.result.is_ok(), skipped, case.met) {
        (false, _, _) | (true, false, false) => Verdict::Undecided,
        (true, true, true) => Verdict::Wrong,
        (true, true, false) | (true, false, true) => Verdict::Right,
    };
    scored(
        (&case.goal, &case.open_todos, case.met),
        (skipped, noul(&outcome, GOAL_MET_QUESTION)),
        vec![verdict],
        outcome.latency_ms,
    )
}

async fn subagent_case(decisions: &Decisions, case: SubagentCase) -> Scored {
    let questions = questions::SUBAGENT.as_ref().expect(SET_INVALID);
    let state = routing_state(&RoutingTask {
        label: &case.label,
        prompt: Some(&case.prompt),
        mode: case.mode,
        profile: case.profile.as_deref(),
    });
    let outcome = evaluate(
        decisions,
        DecisionFeature::SubagentRouting,
        &state,
        questions,
    )
    .await;
    let threshold = decisions.config().thresholds.routing_confidence;
    let route = outcome
        .result
        .as_ref()
        .ok()
        .and_then(|response| subagent_job(response, threshold))
        .map(|purpose| match purpose {
            ModelPurpose::Fast => FAST,
            ModelPurpose::Best => BEST,
            _ => NONE,
        });
    let verdict = matched(outcome.result.is_ok(), route, case.route.as_deref());
    scored(
        (
            &case.label,
            &case.prompt,
            &case.mode,
            &case.profile,
            &case.route,
        ),
        (route, answers(&outcome)),
        vec![verdict],
        outcome.latency_ms,
    )
}

async fn skill_case(decisions: &Decisions, case: SkillCase) -> Scored {
    let inventory = case
        .skills
        .into_iter()
        .map(|skill| SuggestionCandidate {
            name: skill.name,
            description: skill.description,
            example: None,
        })
        .collect();
    let candidates = match skill_shortlist(&case.request, inventory, &BTreeSet::new()) {
        Ok(skills) => narrow_skills(
            decisions,
            &case.request,
            skills,
            &DecisionContext::default(),
            None,
            &CancelToken::none(),
        )
        .await
        .unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    suggestion_case(decisions, &SKILLS, &case.request, &case.expect, &candidates).await
}

#[derive(Default)]
struct CodeMeter {
    positives: usize,
    negatives: usize,
    shortlisted: usize,
    negative_calls: usize,
    tally: Tally,
    latencies: Vec<u64>,
}

impl CodeMeter {
    fn record(&mut self, expected: &str, candidates: &[SuggestionCandidate], scored: &Scored) {
        if expected == NONE {
            self.negatives += 1;
            self.negative_calls += usize::from(!candidates.is_empty());
        } else {
            self.positives += 1;
            self.shortlisted += usize::from(candidates.iter().any(|c| c.name == expected));
        }
        match scored.verdicts[..] {
            [Verdict::Right] => self.tally.right += 1,
            [Verdict::Wrong] => self.tally.wrong += 1,
            [Verdict::Undecided] => self.tally.undecided += 1,
            _ => unreachable!("one module choice per request"),
        }
        // Measure actual endpoint waits, not zeroes for requests the gate skipped.
        if !candidates.is_empty() {
            self.latencies.push(scored.latency_ms);
        }
    }

    fn report(mut self, cohort: &str) -> Tally {
        self.latencies.sort_unstable();
        self.tally.p50_ms = percentile(&self.latencies, P50);
        self.tally.p95_ms = percentile(&self.latencies, P95);
        println!(
            "{CODE_SUITE} {cohort}: positives shortlisted {}/{}, negatives reaching engine {}/{}, calls {}; {:?}",
            self.shortlisted,
            self.positives,
            self.negative_calls,
            self.negatives,
            self.latencies.len(),
            self.tally
        );
        self.tally
    }
}

async fn run_code(feature: &str, decisions: &Decisions) -> bool {
    let fixture: Fixture<CodeCase> =
        serde_json::from_str(include_str!("eval/code.json")).expect(SET_INVALID);
    let dev_only = env::var_os(CODE_DEV_ONLY_ENV).is_some();
    let (mut dev, mut held, mut all) = (
        CodeMeter::default(),
        CodeMeter::default(),
        CodeMeter::default(),
    );
    for case in fixture.cases {
        if dev_only && case.cohort == CodeCohort::HeldOut {
            continue;
        }
        let candidates = case.candidates();
        let scored = suggestion_case(
            decisions,
            &MODULES,
            &case.request,
            &case.expect,
            &candidates,
        )
        .await;
        let meter = match case.cohort {
            CodeCohort::Development => &mut dev,
            CodeCohort::HeldOut => &mut held,
        };
        meter.record(&case.expect, &candidates, &scored);
        all.record(&case.expect, &candidates, &scored);
        if verbose()
            || case.cohort == CodeCohort::Development && scored.verdicts != [Verdict::Right]
        {
            println!(
                "  {feature} {:?}: {} (candidates {:?})",
                scored.verdicts,
                scored.label,
                candidates.iter().map(|c| &c.name).collect::<Vec<_>>()
            );
        }
    }
    dev.report("development");
    if dev_only {
        return true;
    }
    held.report("held_out");
    let measured = all.report("all");
    println!(
        "{feature} baseline {:?}: {}",
        fixture.baseline,
        fixture.baseline_note.unwrap_or_default()
    );
    let passed =
        measured.right >= fixture.baseline.right && measured.wrong <= fixture.baseline.wrong;
    if !passed {
        println!("{feature} {BELOW_BASELINE}");
    }
    passed
}

async fn suggestion_case(
    decisions: &Decisions,
    spec: &SuggestionSpec,
    request: &str,
    expect: &str,
    candidates: &[SuggestionCandidate],
) -> Scored {
    let expected = expected_choice(expect);
    let Some(questions) = suggestion_questions(spec, candidates) else {
        return scored(
            (request, expect),
            None::<&str>,
            vec![matched(true, None, expected)],
            0,
        );
    };
    let outcome = evaluate(
        decisions,
        spec.feature.clone(),
        &suggestion_state(request),
        &questions,
    )
    .await;
    let threshold = decisions.config().thresholds.routing_confidence;
    let chosen = suggested_choice(spec, &outcome, candidates, threshold).map(|c| c.name.as_str());
    scored(
        (request, expect),
        (chosen, answers(&outcome)),
        vec![matched(outcome.result.is_ok(), chosen, expected)],
        outcome.latency_ms,
    )
}

#[test]
fn code_suggestion_eval_candidates() {
    let fixture: Fixture<CodeCase> = serde_json::from_str(include_str!("eval/code.json")).unwrap();
    for case in fixture.cases {
        let candidates = case.candidates();
        let names: Vec<_> = candidates.iter().map(|c| c.name.as_str()).collect();
        if let Some(expected) = expected_choice(&case.expect) {
            assert!(names.contains(&expected), "{}: {names:?}", case.request);
        }
        assert!(names.iter().all(|&name| !case.unavailable.contains(name)
            && !case.used.contains(name)
            && !matches!(name, "mcp" | "decisions" | "embeddings")));
    }
}

async fn memory_search_case(judge: &Judge, case: RankCase) -> Ranking {
    let notes = memory_notes(&case.candidates).expect(RANK_FIXTURE_INVALID);
    let started = Instant::now();
    let (ranking, _) = relevance::rank_search(judge, &case.query, &notes).await;
    Ranking {
        order: ranking.map_or_else(|| lexical(&notes), |ranking| ranking.kept),
        advised: Vec::new(),
        latency_ms: latency_since(started),
    }
}

/// A recall end to end: the case's notes are the store, the word pool picks
/// what the engine judges, and notes the pool missed rank last. `indexed`
/// recalls as with `[memory] index` on, reading the store's index first.
async fn memory_recall_case(judge: &Judge, case: RankCase, indexed: bool) -> Ranking {
    let recalled = recall(judge, &case, indexed).await;
    let mut order: Vec<usize> = match &recalled.advice {
        Some(advice) => advice
            .order()
            .into_iter()
            .map(|index| recalled.pooled[index])
            .collect(),
        None => recalled.pooled.clone(),
    };
    order.extend((0..case.candidates.len()).filter(|index| !recalled.pooled.contains(index)));
    Ranking {
        order,
        advised: recalled.advice.map_or_else(Vec::new, |advice| {
            advice
                .advised
                .iter()
                .map(|index| recalled.pooled[*index])
                .collect()
        }),
        latency_ms: recalled.latency_ms,
    }
}

/// What one recall case pooled, by fixture index, and what the engine said
/// of the pool.
struct Recalled {
    pooled: Vec<usize>,
    advice: Option<Advice>,
    latency_ms: u64,
}

async fn recall(judge: &Judge, case: &RankCase, indexed: bool) -> Recalled {
    let notes = memory_notes(&case.candidates).expect(RANK_FIXTURE_INVALID);
    let state = tempfile::tempdir().unwrap();
    let written: Vec<(&str, &str)> = notes
        .iter()
        .map(|note| (note.hit.name.as_str(), note.excerpt.as_str()))
        .collect();
    let store = note_store(state.path(), &written);
    give_cues(&store, &case.candidates);
    let todos = case.focus.todos();
    let query = RecallQuery::new(
        &case.query,
        RecallFocus {
            todos: &todos,
            previous_request: case.focus.previous_request.as_deref(),
            goal: None,
        },
    );
    let started = Instant::now();
    let pool = match indexed {
        true => {
            let (events, _received) = flume::unbounded();
            let sink = NoteSink::new(EventSender::new(events, 0), NoteAnchor::History(0));
            relevance::gathered_pool(judge, Arc::clone(&store), &query, &sink, true).await
        }
        false => relevance::fresh_recall_pool(&store, &query),
    };
    let pooled = pool
        .iter()
        .map(|pooled| {
            notes
                .iter()
                .position(|note| note.hit.name == pooled.hit.name)
                .expect(POOL_OUTSIDE_FIXTURE)
        })
        .collect();
    let advice = match pool.is_empty() {
        true => None,
        false => relevance::recall_advice(judge, &query, &pool).await.ok(),
    };
    Recalled {
        pooled,
        advice,
        latency_ms: latency_since(started),
    }
}

/// Prints how many relevant notes reach the pool, and what each threshold
/// in [`RECALL_SWEEP`] would name. Never gates the run.
async fn report_recall_sweep(judge: &Judge, fixture: &str) {
    let fixture = rank_fixture(fixture).expect(RANK_FIXTURE_INVALID);
    let mut relevant_total = 0;
    let mut pooled_relevant = 0;
    let mut unrelated_best = 0.0_f64;
    let mut runs = Vec::new();
    for case in &fixture.cases {
        let recalled = recall(judge, case, false).await;
        relevant_total += case.relevant.len();
        pooled_relevant += recalled
            .pooled
            .iter()
            .filter(|index| case.relevant.contains(index))
            .count();
        let missed: Vec<&str> = case
            .relevant
            .iter()
            .filter(|index| !recalled.pooled.contains(index))
            .filter_map(|index| case.candidates[*index][NAME_FIELD].as_str())
            .collect();
        if !missed.is_empty() {
            println!("  memory_recall {:?}: pool missed {missed:?}", case.query);
        }
        if let Some(advice) = &recalled.advice {
            unrelated_best = recalled
                .pooled
                .iter()
                .zip(advice.scores())
                .filter(|(index, _)| !case.relevant.contains(index))
                .fold(unrelated_best, |best, (_, score)| best.max(*score));
        }
        let scored: Vec<(usize, f64)> = recalled.advice.as_ref().map_or_else(Vec::new, |advice| {
            recalled
                .pooled
                .iter()
                .copied()
                .zip(advice.scores().iter().copied())
                .collect()
        });
        runs.push((scored, &case.relevant));
    }
    println!(
        "memory_recall pool_recall {:.3} ({pooled_relevant}/{relevant_total}), best unrelated score {unrelated_best:.3}",
        ratio(pooled_relevant, relevant_total)
    );
    for threshold in RECALL_SWEEP {
        let (mut named, mut wrong, mut right) = (0, 0, 0);
        for (scored, relevant) in &runs {
            let mut confident: Vec<&(usize, f64)> = scored
                .iter()
                .filter(|(_, score)| *score >= threshold)
                .collect();
            confident.sort_by(|a, b| b.1.total_cmp(&a.1));
            for (index, _) in confident.into_iter().take(MAX_RECALLED) {
                named += 1;
                match relevant.contains(index) {
                    true => right += 1,
                    false => wrong += 1,
                }
            }
        }
        println!(
            "  at {threshold:.2}: named {named}, recall {:.3}, false advice {:.3}",
            ratio(right, relevant_total),
            ratio(wrong, named)
        );
    }
}

fn ratio(part: usize, whole: usize) -> f64 {
    match whole {
        0 => 0.0,
        whole => part as f64 / whole as f64,
    }
}

/// A project's notes, the sessions that read them, the topic index a dream
/// wrote over them, and held-out requests labelled with the notes they need.
/// The row ranking is scored on the rows naming a needed note, and each
/// [`Arm`] on the notes recall then names.
#[derive(Deserialize)]
struct IndexFixture {
    k: usize,
    baseline: RankTally,
    baseline_note: Option<String>,
    notes: Vec<FixtureNote>,
    history: Vec<PastSession>,
    /// How the dream that wrote `rows` ran.
    rows_source: String,
    rows: Vec<FixtureRow>,
    cases: Vec<IndexCase>,
}

/// A session of the bench's project before its requests: what it asked and
/// the notes it read, which give each note the readers a dream weighs.
#[derive(Deserialize)]
struct PastSession {
    query: String,
    read: Vec<String>,
}

impl IndexFixture {
    /// What a dream over the bench's project is shown: no rows yet, and each
    /// note with how many sessions of `history` read it.
    fn ground(&self) -> IndexGround {
        let notes = self
            .notes
            .iter()
            .zip(0_u64..)
            .map(|(note, seq)| {
                let readers = self
                    .history
                    .iter()
                    .filter(|session| session.read.contains(&note.name))
                    .count() as u64;
                let ready = IndexNote {
                    heading: note.heading.clone(),
                    readers,
                    seq,
                };
                (note.name.clone(), ready)
            })
            .collect();
        IndexGround {
            rows: Vec::new(),
            notes,
        }
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.notes.iter().position(|note| note.name == name)
    }

    /// The rows that fit `case`: those naming a note it needs.
    fn fitting_rows(&self, case: &IndexCase) -> BTreeSet<usize> {
        (0..self.rows.len())
            .filter(|row| {
                self.rows[*row]
                    .notes
                    .iter()
                    .any(|name| case.notes.contains(name))
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct FixtureRow {
    topic: String,
    cue: String,
    notes: Vec<String>,
}

impl FixtureRow {
    fn row(&self) -> IndexRow {
        IndexRow {
            topic: self.topic.clone(),
            cue: self.cue.clone(),
            names: self.notes.clone(),
        }
    }

    fn candidate(&self) -> Value {
        json!({TOPIC_FIELD: self.topic, CUE_FIELD: self.cue, NOTES_FIELD: self.notes})
    }
}

#[derive(Deserialize)]
struct IndexCase {
    query: String,
    notes: BTreeSet<String>,
}

/// How an arm's recall pools the notes the engine then judges.
#[derive(Clone, Copy, PartialEq)]
enum Arm {
    /// By the words the notes share with the request, as with the index off.
    Plain,
    /// The notes of the rows sharing the most words first, as with the index
    /// on and the `memory_index` feature off.
    WordRows,
    /// The notes of the rows the engine picks first.
    EngineRows,
}

const ARMS: [(Arm, &str); 3] = [
    (Arm::Plain, "plain notes"),
    (Arm::WordRows, "rows by words"),
    (Arm::EngineRows, "rows by engine"),
];

/// Scores the engine's pick of index rows against the rows naming a needed
/// note, gated on the stored baseline, then scores the notes each [`Arm`]'s
/// recall names, which never gates.
async fn run_memory_index(feature: &str, fixture: &str, judge: &Judge) -> bool {
    let bench: IndexFixture = serde_json::from_str(fixture).expect(INDEX_FIXTURE_INVALID);
    println!("{feature} rows: {}", bench.rows_source);
    let topics: Vec<IndexRow> = bench.rows.iter().map(FixtureRow::row).collect();
    let candidates: Vec<Value> = bench.rows.iter().map(FixtureRow::candidate).collect();
    let ranked = checked(RankFixture {
        k: bench.k,
        baseline: bench.baseline.clone(),
        baseline_note: bench.baseline_note.clone(),
        cases: bench
            .cases
            .iter()
            .map(|case| RankCase {
                query: case.query.clone(),
                candidates: candidates.clone(),
                relevant: bench.fitting_rows(case),
                focus: CaseFocus::default(),
            })
            .collect(),
    })
    .expect(INDEX_FIXTURE_INVALID);
    let passed = score_ranked(feature, ranked, |case| {
        memory_index_case(judge, &topics, case)
    })
    .await;
    let mut tallies = Vec::new();
    for (arm, label) in ARMS {
        tallies.push(report_arm(&bench, &topics, arm, label).await);
    }
    let beats = |arm: &RankTally, control: &RankTally| {
        recorded(arm.ndcg_at_k) > recorded(control.ndcg_at_k)
            && arm.false_advice_rate <= control.false_advice_rate
    };
    let [plain, words, engine] = tallies.as_slice() else {
        unreachable!("{INDEX_FIXTURE_INVALID}");
    };
    println!(
        "{feature} rows by engine beat plain notes: {}, rows by words: {}",
        beats(engine, plain),
        beats(engine, words)
    );
    passed
}

async fn memory_index_case(judge: &Judge, topics: &[IndexRow], case: RankCase) -> Ranking {
    let query = RecallQuery::new(&case.query, RecallFocus::default());
    let offered: Vec<&IndexRow> = topics.iter().collect();
    let started = Instant::now();
    let picked = relevance::pick_topics(judge, &query, &offered)
        .await
        .map_err(|_| ENGINE_FAILED)
        .unwrap();
    Ranking {
        order: picked.reranked.order(),
        advised: picked.picked,
        latency_ms: latency_since(started),
    }
}

/// Scores the notes `arm`'s recall names over the bench: every note, the
/// engine's order of the pool first, against the notes each request needs.
/// Prints the share of needed notes the pool held. Each arm asks a service
/// of its own, so no arm answers from another's cache. Panics when the engine
/// fails, so a failure never reads as an arm's choice.
async fn report_arm(bench: &IndexFixture, topics: &[IndexRow], arm: Arm, label: &str) -> RankTally {
    let state = tempfile::tempdir().unwrap();
    let rows_mode = match arm {
        Arm::WordRows => FeatureMode::Off,
        Arm::Plain | Arm::EngineRows => FeatureMode::Enforce,
    };
    let judge = &Judge {
        decisions: service_with(
            &env::var(URL_ENV).expect(URL_MISSING),
            StateDir::from_path(state.path().into()),
            rows_mode,
        ),
        context: DecisionContext::default(),
        permissions: None,
        cancel: CancelToken::none(),
    };
    let written: Vec<(&str, &str)> = bench
        .notes
        .iter()
        .map(|note| (note.name.as_str(), note.body.as_str()))
        .collect();
    let store = note_store(state.path(), &written);
    if arm != Arm::Plain {
        let read = store.live_seqs().unwrap();
        let replaced = store
            .journal()
            .replace_index(store.scope(), topics, &read, None)
            .unwrap()
            .expect(INDEX_FIXTURE_INVALID);
        assert_eq!(replaced.stored, topics.len(), "{INDEX_FIXTURE_INVALID}");
    }
    let (events, received) = flume::unbounded();
    let sink = NoteSink::new(EventSender::new(events, 0), NoteAnchor::History(0));
    let mut meter = RankMeter::default();
    let (mut labelled, mut pooled) = (0, 0);
    for case in &bench.cases {
        let query = RecallQuery::new(&case.query, RecallFocus::default());
        let started = Instant::now();
        let pool =
            relevance::gathered_pool(judge, Arc::clone(&store), &query, &sink, arm != Arm::Plain)
                .await;
        let advice = match pool.is_empty() {
            true => None,
            false => Some(
                relevance::recall_advice(judge, &query, &pool)
                    .await
                    .map_err(|_| ENGINE_FAILED)
                    .unwrap(),
            ),
        };
        let latency_ms = latency_since(started);
        assert!(
            !received.drain().any(|envelope| matches!(
                envelope.event,
                AgentEvent::Decision(note) if note.outcome == NoteOutcome::FellBack
            )),
            "{ENGINE_FAILED}"
        );
        let pooled_at: Vec<usize> = pool
            .iter()
            .map(|note| bench.position(&note.hit.name).expect(POOL_OUTSIDE_FIXTURE))
            .collect();
        let relevant: BTreeSet<usize> = case
            .notes
            .iter()
            .map(|name| bench.position(name).expect(INDEX_FIXTURE_INVALID))
            .collect();
        let mut order: Vec<usize> = match &advice {
            Some(advice) => advice
                .order()
                .into_iter()
                .map(|index| pooled_at[index])
                .collect(),
            None => pooled_at.clone(),
        };
        order.extend((0..bench.notes.len()).filter(|index| !pooled_at.contains(index)));
        let advised = advice.map_or_else(Vec::new, |advice| {
            advice
                .advised
                .iter()
                .map(|index| pooled_at[*index])
                .collect()
        });
        labelled += relevant.len();
        pooled += pooled_at
            .iter()
            .filter(|index| relevant.contains(index))
            .count();
        meter.add(
            &Ranking {
                order,
                advised,
                latency_ms,
            },
            &relevant,
            bench.k,
        );
    }
    let tally = meter.tally(true);
    println!(
        "memory_index {label}: pool coverage {:.3} ({pooled}/{labelled}), {}",
        ratio(pooled, labelled),
        tally.summary()
    );
    tally
}

/// Runs one index-only dream over the bench's notes and history on a real
/// model, through the dream's prompt and validation, and prints the rows
/// that pass in the fixture's shape, to check in as `rows`. The model answers
/// in a headless `caudra` run, the one on `PATH`, signed in as for a session.
///
/// ```text
/// CAUDRA_INDEX_DREAM_MODEL=anthropic/claude-sonnet-5-5 cargo nextest run -p caudra-agent \
///     --run-ignored only -E 'test(index_dream_writes_the_bench_rows)' --no-capture
/// ```
#[test]
#[ignore = "needs CAUDRA_INDEX_DREAM_MODEL"]
fn index_dream_writes_the_bench_rows() {
    let model = env::var(DREAM_MODEL_ENV).expect(DREAM_MODEL_MISSING);
    let bench: IndexFixture = serde_json::from_str(include_str!("eval/memory_index.json")).unwrap();
    let ground = bench.ground();
    let nonce = dream_prompt::nonce();
    let prompt = format!(
        "{}{}{DREAM_REPLAY_NOTE}{}",
        dream_prompt::prompt(&[], &HashMap::new(), "", &nonce),
        ground.section(&nonce),
        *DREAM_OUTPUT_SCHEMA
    );
    let ran = Command::new(DREAM_CLI)
        .args([
            "--print",
            "--ephemeral",
            "--output-format",
            "json",
            "--model",
            &model,
        ])
        .args(["--prompt", &prompt])
        .output()
        .expect(DREAM_UNREADABLE);
    let answer: Value = serde_json::from_slice(&ran.stdout).expect(DREAM_UNREADABLE);
    let text = answer[DREAM_RESULT_FIELD].as_str().expect(DREAM_UNREADABLE);
    println!("{text}");
    let json =
        &text[text.find('{').expect(DREAM_UNREADABLE)..=text.rfind('}').expect(DREAM_UNREADABLE)];
    let report: DreamReport = serde_json::from_str(json).expect(DREAM_UNREADABLE);

    let (index, dropped) = index_validate(&report, Some(&ground));

    let rows: Vec<Value> = index
        .expect(DREAM_UNREADABLE)
        .rows
        .iter()
        .map(|row| json!({TOPIC_FIELD: row.topic, CUE_FIELD: row.cue, NOTES_FIELD: row.names}))
        .collect();
    println!("dropped: {dropped:?}");
    println!("{}", serde_json::to_string_pretty(&rows).unwrap());
}

/// View lines shared by every case, each labelled with the lines worth
/// zooming into for its question.
#[derive(Deserialize)]
struct ViewQaFixture {
    k: usize,
    baseline: RankTally,
    baseline_note: Option<String>,
    lines: Vec<String>,
    cases: Vec<ViewQaCase>,
}

#[derive(Deserialize)]
struct ViewQaCase {
    query: String,
    relevant: BTreeSet<usize>,
}

async fn run_view_qa(feature: &str, fixture: &str, judge: &Judge) -> bool {
    let qa: ViewQaFixture = serde_json::from_str(fixture).expect(VIEW_QA_INVALID);
    let candidates: Vec<Value> = qa
        .lines
        .iter()
        .map(|line| json!({LINE_FIELD: line}))
        .collect();
    let fixture = checked(RankFixture {
        k: qa.k,
        baseline: qa.baseline,
        baseline_note: qa.baseline_note,
        cases: qa
            .cases
            .into_iter()
            .map(|case| RankCase {
                query: case.query,
                candidates: candidates.clone(),
                relevant: case.relevant,
                focus: CaseFocus::default(),
            })
            .collect(),
    })
    .expect(VIEW_QA_INVALID);
    score_ranked(feature, fixture, |case| memory_view_qa_case(judge, case)).await
}

/// The view lines the engine judges worth zooming into for the case's
/// question, best first, naming at most [`MAX_RECALL_ROWS`] at or above
/// `index_confidence`, as recall picks index rows.
async fn memory_view_qa_case(judge: &Judge, case: RankCase) -> Ranking {
    let state = json!({QUESTION_FIELD: case.query});
    let started = Instant::now();
    let scored = judge
        .decisions
        .rerank(
            Rerank {
                feature: DecisionFeature::MemoryIndex,
                relevance: &VIEW_QA,
                query: &state,
                candidates: &case.candidates,
            },
            &judge.context,
            None,
            &judge.cancel,
        )
        .await
        .scored();
    let latency_ms = latency_since(started);
    let Ok((reranked, _)) = scored else {
        return Ranking {
            order: (0..case.candidates.len()).collect(),
            advised: Vec::new(),
            latency_ms,
        };
    };
    let bar = judge.decisions.config().thresholds.index_confidence;
    let scores = reranked.scores();
    let order = reranked.order();
    let advised = order
        .iter()
        .copied()
        .take_while(|index| scores[*index] >= bar)
        .take(MAX_RECALL_ROWS)
        .collect();
    Ranking {
        order,
        advised,
        latency_ms,
    }
}

async fn memory_duplicates_case(judge: &Judge, case: RankCase) -> Ranking {
    let notes = memory_notes(&case.candidates).expect(RANK_FIXTURE_INVALID);
    let (name, content) = new_note(&case.query).expect(RANK_FIXTURE_INVALID);
    let started = Instant::now();
    let advice = relevance::duplicate_advice(judge, name, content, &notes).await;
    advised(advice.ok(), &notes, started)
}

async fn history_search_case(judge: &Judge, case: RankCase) -> Ranking {
    let hits = history_hits(&case.candidates).expect(RANK_FIXTURE_INVALID);
    let started = Instant::now();
    let judged = history::judge_pool(judge, &case.query, &hits, HistorySort::Relevance).await;
    Ranking {
        order: judged
            .ok()
            .filter(PoolJudgement::applied)
            .map_or_else(|| (0..hits.len()).collect(), |judged| judged.kept),
        advised: Vec::new(),
        latency_ms: latency_since(started),
    }
}

/// The matches a history case offers, in keyword order, as the index would.
fn history_hits(candidates: &[Value]) -> Result<Vec<HistoryHit>, &'static str> {
    candidates
        .iter()
        .map(|candidate| {
            let excerpt = FixtureExcerpt::deserialize(candidate).map_err(|_| EXCERPT_INVALID)?;
            let at_ms = excerpt
                .date
                .parse::<civil::Date>()
                .ok()
                .and_then(|date| date.to_zoned_datetime(TimeZone::UTC).ok())
                .and_then(|day| u64::try_from(day.timestamp().as_millisecond()).ok())
                .ok_or(EXCERPT_INVALID)?;
            Ok(HistoryHit {
                reference: HistoryRef {
                    session: SessionId::generate(),
                    stream: HistoryStream::Main,
                    item: ItemId::generate(),
                },
                session_title: excerpt.title,
                project: String::new(),
                kind: excerpt.kind.parse().map_err(|_| EXCERPT_INVALID)?,
                tool: excerpt.tool,
                at_ms,
                score: 0.0,
                snippet: Snippet {
                    text: excerpt.snippet,
                    highlights: Vec::new(),
                },
            })
        })
        .collect()
}

/// The notes a memory case offers, in its order, as the store would.
fn memory_notes(candidates: &[Value]) -> Result<Vec<Candidate>, &'static str> {
    (0..)
        .zip(candidates)
        .map(|(seq, candidate)| {
            let note = FixtureNote::deserialize(candidate).map_err(|_| NOTE_INVALID)?;
            Ok(Candidate {
                hit: Hit {
                    seq,
                    name: note.name,
                    heading: note.heading,
                    line: None,
                },
                excerpt: note.body,
            })
        })
        .collect()
}

/// Gives each fixture note its cue words, as a dream's `keywords` would.
fn give_cues(store: &MemoryStore, candidates: &[Value]) {
    let changes: Vec<NoteChange> = candidates
        .iter()
        .filter_map(|candidate| FixtureNote::deserialize(candidate).ok())
        .filter(|note| !note.cues.is_empty())
        .map(|note| NoteChange {
            name: note.name,
            expected: Expected {
                body: Holds::Any,
                cues: None,
            },
            body: BodyChange::Keep,
            cues: Some(note.cues),
            verified: None,
        })
        .collect();
    if changes.is_empty() {
        return;
    }
    let group = ChangeGroup {
        changes,
        origin: EntryOrigin::External,
        provenance: Provenance::default(),
        ledger: Ledger::Silent,
        now_ms: 0,
    };
    store.apply_group(&group).unwrap().expect(NOTE_INVALID);
}

fn new_note(query: &str) -> Result<(&str, &str), &'static str> {
    query
        .split_once(NEW_NOTE_SEPARATOR)
        .filter(|(name, content)| !name.trim().is_empty() && !content.trim().is_empty())
        .ok_or(NEW_NOTE_INVALID)
}

fn lexical(notes: &[Candidate]) -> Vec<usize> {
    (0..notes.len()).collect()
}

fn advised(advice: Option<Advice>, notes: &[Candidate], started: Instant) -> Ranking {
    let latency_ms = latency_since(started);
    match advice {
        Some(advice) => Ranking {
            order: advice.order(),
            advised: advice.advised,
            latency_ms,
        },
        None => Ranking {
            order: lexical(notes),
            advised: Vec::new(),
            latency_ms,
        },
    }
}

async fn source_code_context_case(decisions: &Decisions, case: RankCase) -> Ranking {
    let mut rows: Vec<(usize, SymbolRow)> = case
        .candidates
        .into_iter()
        .map(|candidate| serde_json::from_value(candidate).expect(SYMBOL_ROW_INVALID))
        .enumerate()
        .collect();
    let started = Instant::now();
    rerank_source_code_context(
        &mut rows,
        |(_, row)| CodeSymbol {
            name: &row.name,
            kind: &row.kind,
            path: &row.path,
            line_start: row.line_start,
            line_end: row.line_end,
            callers: row.callers,
            calls: row.calls,
        },
        &case.query,
        decisions,
        &DecisionContext::default(),
        None,
        &CancelToken::none(),
    )
    .await;
    Ranking {
        order: rows.iter().map(|(index, _)| *index).collect(),
        advised: Vec::new(),
        latency_ms: latency_since(started),
    }
}

async fn compaction_retention_case(decisions: &Decisions, case: RankCase) -> Ranking {
    let results = tool_results(&case.candidates).expect(TOOL_RESULT_INVALID);
    let views: Vec<ToolResultView<'_>> = results
        .iter()
        .map(|result| ToolResultView {
            tool: &result.tool,
            input: Some(&result.input),
            content: &result.content,
            output_id: Some(EVAL_OUTPUT_ID),
        })
        .collect();
    let retention = Retention {
        decisions: decisions.clone(),
        context: DecisionContext::default(),
        query: retention_query(None, &[], Some(&case.query)).expect(RANK_CASE_EMPTY),
        permissions: None,
    };
    let started = Instant::now();
    let kept = select_tool_results(&retention, &views, &CancelToken::none())
        .await
        .map(|selection| selection.kept)
        .unwrap_or_default();
    Ranking {
        order: kept
            .iter()
            .copied()
            .chain((0..views.len()).filter(|index| !kept.contains(index)))
            .collect(),
        advised: Vec::new(),
        latency_ms: latency_since(started),
    }
}

/// Lays the case's windows out as one output, each padded with blank lines
/// to a whole window, and asks the feature which of them to point at.
async fn output_pointers_case(decisions: &Decisions, case: RankCase) -> Ranking {
    let (command, request) = pointer_query(&case.query).expect(POINTER_QUERY_INVALID);
    let windows = pointer_windows(&case.candidates).expect(POINTER_WINDOW_INVALID);
    let text = pointer_output(&windows);
    let focus = output_focus(&[], Some(request)).expect(RANK_CASE_EMPTY);
    let input = json!({POINTER_COMMAND_KEY: command});
    let started = Instant::now();
    let advice = advise_pointers(
        OmittedOutput {
            focus: &focus,
            tool: POINTER_TOOL,
            input: &input,
            text: &text,
            lines: POINTER_FIRST_OMITTED
                ..=POINTER_FIRST_OMITTED + windows.len() * MIN_WINDOW_LINES - 1,
        },
        decisions,
        &DecisionContext::default(),
        None,
        &CancelToken::none(),
    )
    .await;
    let latency_ms = latency_since(started);
    match advice {
        Ok(advice) => Ranking {
            order: advice.order(),
            advised: advice.advised,
            latency_ms,
        },
        Err(_) => Ranking {
            order: (0..windows.len()).collect(),
            advised: Vec::new(),
            latency_ms,
        },
    }
}

fn pointer_query(query: &str) -> Result<(&str, &str), &'static str> {
    query
        .split_once(POINTER_QUERY_SEPARATOR)
        .filter(|(command, request)| !command.trim().is_empty() && !request.trim().is_empty())
        .ok_or(POINTER_QUERY_INVALID)
}

fn pointer_windows(candidates: &[Value]) -> Result<Vec<&str>, &'static str> {
    if candidates.len() > MAX_WINDOWS {
        return Err(POINTER_WINDOW_INVALID);
    }
    candidates
        .iter()
        .map(|candidate| {
            candidate
                .as_str()
                .filter(|window| window.split(POINTER_LINE_BREAK).count() <= MIN_WINDOW_LINES)
                .ok_or(POINTER_WINDOW_INVALID)
        })
        .collect()
}

fn pointer_output(windows: &[&str]) -> String {
    let mut lines = vec![POINTER_OUTPUT_HEAD];
    for window in windows {
        let window_lines: Vec<&str> = window.split(POINTER_LINE_BREAK).collect();
        let padding = MIN_WINDOW_LINES - window_lines.len();
        lines.extend(window_lines);
        lines.extend(iter::repeat_n("", padding));
    }
    lines.push(POINTER_OUTPUT_TAIL);
    lines.join(POINTER_LINE_BREAK)
}

#[test]
fn output_pointers_fixture_cases_lay_out_whole_windows() {
    let fixture =
        rank_fixture(include_str!("eval/output_pointers.json")).expect(POINTER_WINDOW_INVALID);
    for case in &fixture.cases {
        pointer_query(&case.query).unwrap();
        let windows = pointer_windows(&case.candidates).unwrap();
        let output = pointer_output(&windows);
        assert_eq!(
            output.split(POINTER_LINE_BREAK).count(),
            POINTER_FIRST_OMITTED + windows.len() * MIN_WINDOW_LINES
        );
    }
}

fn tool_results(candidates: &[Value]) -> Result<Vec<FixtureToolResult>, &'static str> {
    candidates
        .iter()
        .map(|candidate| FixtureToolResult::deserialize(candidate).map_err(|_| TOOL_RESULT_INVALID))
        .collect()
}

#[test]
fn compaction_retention_fixture_candidates_are_tool_results() {
    let fixture =
        rank_fixture(include_str!("eval/compaction_retention.json")).expect(TOOL_RESULT_INVALID);
    for case in &fixture.cases {
        tool_results(&case.candidates).expect(TOOL_RESULT_INVALID);
    }
}

#[test]
fn source_code_context_fixture_candidates_are_symbol_rows() {
    let fixture =
        rank_fixture(include_str!("eval/source_code_context.json")).expect(SYMBOL_ROW_INVALID);
    for candidate in fixture.cases.into_iter().flat_map(|case| case.candidates) {
        serde_json::from_value::<SymbolRow>(candidate).expect(SYMBOL_ROW_INVALID);
    }
}

const SYNTHETIC_FEATURE: &str = "synthetic";
const RANK_QUERY: &str = "how are releases tagged";
const METRIC_TOLERANCE: f64 = 1e-12;
const RANK_ENFORCED: &str = r#"{
    "k": 2,
    "baseline": {"ndcg_at_k": 0.9, "recall_at_k": 0.9},
    "cases": [
        {"query": "how are releases tagged", "candidates": [{"name": "build"}, {"name": "lint"}, {"name": "release"}], "relevant": [2]},
        {"query": "deploy to staging", "candidates": [{"name": "fonts"}], "relevant": []}
    ]
}"#;
const RANK_ADVISED: &str = r#"{
    "k": 2,
    "baseline": {"ndcg_at_k": 0.9, "recall_at_k": 0.9, "false_advice_rate": 0.0},
    "cases": [
        {"query": "how are releases tagged", "candidates": [{"name": "build"}, {"name": "lint"}, {"name": "release"}], "relevant": [2]},
        {"query": "deploy to staging", "candidates": [{"name": "fonts"}], "relevant": []}
    ]
}"#;

fn rank_source(k: usize, candidates: Value, relevant: Value) -> String {
    json!({
        "k": k,
        "baseline": {"ndcg_at_k": 0.0, "recall_at_k": 0.0},
        "cases": [{"query": RANK_QUERY, "candidates": candidates, "relevant": relevant}],
    })
    .to_string()
}

#[test_case(RANK_ENFORCED, None; "enforced")]
#[test_case(RANK_ADVISED, None; "advised")]
#[test_case(include_str!("eval/source_code_context.json"), None; "source_code_context")]
#[test_case(include_str!("eval/compaction_retention.json"), None; "compaction_retention")]
#[test_case(include_str!("eval/output_pointers.json"), None; "output_pointers")]
#[test_case("{}", Some(RANK_FIXTURE_INVALID); "not_a_fixture")]
#[test_case(&rank_source(0, json!([{}]), json!([0])), Some(RANK_K_ZERO); "k_zero")]
#[test_case(&rank_source(1, json!([{}]), json!([])), Some(RANK_NOTHING_RELEVANT); "nothing_relevant")]
#[test_case(&rank_source(1, json!([]), json!([0])), Some(RANK_CASE_EMPTY); "no_candidates")]
#[test_case(&rank_source(1, json!([{}]), json!([1])), Some(RANK_RELEVANT_OUT_OF_RANGE); "relevant_out_of_range")]
#[test_case(&rank_source(1, json!([{"text": "x".repeat(MAX_STATE_BYTES)}]), json!([0])), Some(RANK_CANDIDATE_UNBOUNDED); "unbounded_candidate")]
fn ranking_fixture_shape_is_checked_offline(source: &str, error: Option<&str>) {
    assert_eq!(rank_fixture(source).err(), error);
}

#[test_case(&[0, 1, 2], &[0], 3, 1.0, 1.0; "relevant_first")]
#[test_case(&[1, 0, 2], &[0], 3, discount(1), 1.0; "relevant_second")]
#[test_case(&[1, 2, 0], &[0], 2, 0.0, 0.0; "relevant_beyond_k")]
#[test_case(&[0, 2, 1], &[0, 1], 2, 1.0 / (1.0 + discount(1)), 0.5; "half_found")]
fn ranking_metrics_score_order_against_labels(
    order: &[usize],
    relevant: &[usize],
    k: usize,
    ndcg: f64,
    recall: f64,
) {
    let relevant: BTreeSet<usize> = relevant.iter().copied().collect();
    assert!((ndcg_at(order, &relevant, k) - ndcg).abs() < METRIC_TOLERANCE);
    assert!((recall_at(order, &relevant, k) - recall).abs() < METRIC_TOLERANCE);
}

#[test_case(26.0 / 27.0, 0.963, true; "a_ratio_printed_as_its_baseline_meets_it")]
#[test_case(0.9624, 0.963, false; "a_ratio_printed_below_its_baseline_misses_it")]
fn a_metric_meets_its_baseline_at_the_precision_it_was_recorded(
    measured: f64,
    baseline: f64,
    meets: bool,
) {
    assert_eq!(recorded(measured) >= baseline, meets);
}

#[test_case(RANK_ENFORCED, true, true, true; "enforced_ranking_meets_baseline")]
#[test_case(RANK_ENFORCED, false, true, false; "lexical_order_regresses")]
#[test_case(RANK_ADVISED, true, true, true; "relevant_advice_meets_baseline")]
#[test_case(RANK_ADVISED, true, false, false; "false_advice_regresses")]
fn ranked_runs_pass_only_at_or_above_the_baseline(
    fixture: &str,
    relevant_first: bool,
    advise_relevant: bool,
    passed: bool,
) {
    let outcome = smol::block_on(run_ranked(
        SYNTHETIC_FEATURE,
        fixture,
        move |case| async move {
            let (mut order, rest): (Vec<usize>, Vec<usize>) = (0..case.candidates.len())
                .partition(|index| relevant_first && case.relevant.contains(index));
            order.extend(rest);
            let advised = match advise_relevant {
                true => case.relevant.iter().copied().collect(),
                false => vec![0],
            };
            Ranking {
                order,
                advised,
                latency_ms: 0,
            }
        },
    ));
    assert_eq!(outcome, passed);
}

#[test_case(include_str!("eval/memory_search.json"), false; "memory_search")]
#[test_case(include_str!("eval/memory_recall.json"), false; "memory_recall")]
#[test_case(include_str!("eval/memory_duplicates.json"), true; "memory_duplicates")]
fn memory_fixtures_hold_what_their_surfaces_take(source: &str, new_note_query: bool) {
    let fixture = rank_fixture(source).unwrap();
    for case in &fixture.cases {
        memory_notes(&case.candidates).unwrap();
        if new_note_query {
            new_note(&case.query).unwrap();
        }
    }
}

#[test]
fn index_fixtures_name_only_what_they_hold() {
    let bench: IndexFixture = serde_json::from_str(include_str!("eval/memory_index.json")).unwrap();
    let names: BTreeSet<&str> = bench.notes.iter().map(|note| note.name.as_str()).collect();
    let named = bench.rows.iter().flat_map(|row| &row.notes);
    let labelled = bench.cases.iter().flat_map(|case| &case.notes);
    let read = bench.history.iter().flat_map(|session| &session.read);
    assert!(
        named
            .chain(labelled)
            .chain(read)
            .all(|name| names.contains(name.as_str()))
    );
    let qa: ViewQaFixture = serde_json::from_str(include_str!("eval/memory_view_qa.json")).unwrap();
    assert!(
        qa.cases
            .iter()
            .flat_map(|case| &case.relevant)
            .all(|line| *line < qa.lines.len())
    );
}

/// The bench's rows are what a dream over its history may write: each passes
/// the dream's validation, so names only notes enough sessions read, and no
/// request the bench asks is one the history already asked.
#[test]
fn the_index_bench_rows_pass_the_dreams_validation() {
    let bench: IndexFixture = serde_json::from_str(include_str!("eval/memory_index.json")).unwrap();
    let report = DreamReport {
        ops: vec![
            json!({"op": "index", "rows": bench.rows.iter().map(FixtureRow::candidate).collect::<Vec<_>>()}),
        ],
        ..DreamReport::default()
    };

    let (index, dropped) = index_validate(&report, Some(&bench.ground()));

    assert_eq!(dropped, Vec::new());
    assert_eq!(index.map(|index| index.rows.len()), Some(bench.rows.len()));
    assert!(bench.cases.iter().all(|case| {
        bench
            .history
            .iter()
            .all(|session| session.query != case.query)
    }));
}

/// A note whose text shares no word with a request reaches the recall pool
/// through the cue words a dream gave it.
#[test]
fn a_cue_brings_a_note_into_the_recall_pool() {
    let fixture = rank_fixture(include_str!("eval/memory_recall.json")).unwrap();
    let case = fixture
        .cases
        .iter()
        .find(|case| case.query == CUED_QUERY)
        .unwrap();
    let notes = memory_notes(&case.candidates).unwrap();
    let written: Vec<(&str, &str)> = notes
        .iter()
        .map(|note| (note.hit.name.as_str(), note.excerpt.as_str()))
        .collect();
    let pooled = |cued: bool| {
        let state = tempfile::tempdir().unwrap();
        let store = note_store(state.path(), &written);
        if cued {
            give_cues(&store, &case.candidates);
        }
        let query = RecallQuery::new(CUED_QUERY, RecallFocus::default());
        relevance::fresh_recall_pool(&store, &query)
            .into_iter()
            .any(|candidate| candidate.hit.name == CUED_NOTE)
    };

    assert!(!pooled(false));
    assert!(pooled(true));
}

#[test]
fn the_history_fixture_holds_what_the_funnel_takes() {
    let fixture = rank_fixture(include_str!("eval/history_search.json")).unwrap();
    for case in &fixture.cases {
        history_hits(&case.candidates).unwrap();
    }
}

#[test_case(json!({"kind": "tool", "tool": null, "date": "2026-01-01", "title": "T", "snippet": "S"}); "unknown_kind")]
#[test_case(json!({"kind": "user", "tool": null, "date": "yesterday", "title": "T", "snippet": "S"}); "not_a_date")]
fn a_history_candidate_must_be_a_match(candidate: Value) {
    assert_eq!(history_hits(&[candidate]).err(), Some(EXCERPT_INVALID));
}

#[test_case(json!({"name": "a.md", "heading": "A"}); "no_body")]
#[test_case(json!("a.md"); "not_a_note")]
fn a_memory_candidate_must_be_a_note(candidate: Value) {
    assert_eq!(memory_notes(&[candidate]).err(), Some(NOTE_INVALID));
}

#[test_case("a.md"; "no_text")]
#[test_case("a.md\n "; "blank_text")]
#[test_case("\nA note"; "no_name")]
fn a_duplicates_query_must_name_the_new_note(query: &str) {
    assert_eq!(new_note(query).err(), Some(NEW_NOTE_INVALID));
}
