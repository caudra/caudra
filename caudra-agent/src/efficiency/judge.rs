//! Labels finished turns through the `task_outcome` decision feature and
//! settles the tasks they close. A session's judge labels and settles its own
//! turns under its own decision settings, once the session has been idle a
//! while and never while a turn runs. It also settles the turns other
//! sessions left once no judge waits for them any more. One process judges a
//! state directory at a time.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions, TryLockError};
use std::sync::Arc;
use std::time::Duration;

use caudra_config::decisions::{DecisionThresholds, FeatureMode};
use caudra_decision::{Answer, NoulAnswer, QuestionSet};
use caudra_providers::{Billing, HistoryItem, HistoryItemKind, UserOrigin};
use caudra_storage::StateDir;
use caudra_storage::efficiency::{Efficiency, Label, NO, Settlement, StoredTurn, TurnRecord, YES};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::SessionError;
use caudra_storage::usage_ledger::LedgerPurpose;
use flume::{Receiver, Sender};
use futures_lite::future;
use serde_json::{Value, json};
use smol::{Task, Timer, unblock};
use tracing::{info, warn};

use super::recording;
use super::tasks::{Assembly, RunSpend, SIZE};
use crate::EventSender;
use crate::decisions::questions::{SUBAGENT_TASK, TASK_OUTCOME};
use crate::decisions::{
    DecisionContext, DecisionFeature, DecisionOutcome, DecisionState, Decisions,
    redact_decision_text, redacted_excerpt,
};
use crate::permissions::PermissionManager;
use crate::speed::now_ms;
use crate::stored_session::{StoredSession, load_stored_session};
use crate::types::AgentEvent;

pub const IDLE_GRACE: Duration = Duration::from_secs(60);
/// Turns one pass sends to the judge; the rest wait for the next.
pub const MAX_JUDGED_PER_PASS: usize = 32;
/// Unanswered judgements in a row after which a pass stops asking.
const MAX_MISSES: usize = 3;
const LEASE_FILE: &str = "efficiency-judge.lock";
/// The bytes of each text the judge reads, largest first: a turn sends the
/// largest whose state fits the decision state's bounds.
const EXCERPT_BYTES: [usize; 4] = [480, 320, 200, 120];
const MAX_TOOL_NAMES: usize = 24;
const CONTEXT_KEY: &str = "efficiency_turn";
/// The `size` choices, smallest first; a task's size is the choice's place.
pub const SIZES: [&str; 5] = ["tiny", "small", "medium", "large", "huge"];
const FEATURE: DecisionFeature = DecisionFeature::TaskOutcome;
/// A yes or no answer at least this likely is a yes.
const EVEN: f64 = 0.5;

/// A turn's id and what the judge is asked about it.
type Asked = (i64, Option<(DecisionState, &'static QuestionSet)>);

/// What a session's judge works with.
pub struct JudgeDeps {
    pub state: StateDir,
    pub session: SessionId,
    pub permissions: Arc<PermissionManager>,
    /// Where the judge's spend is told to the session.
    pub events: EventSender,
}

enum Signal {
    TurnStarted,
    TurnSettled,
}

/// A session's judge, which stops when dropped.
pub struct Judge {
    signals: Sender<Signal>,
    _task: Task<()>,
}

impl Judge {
    pub fn start(deps: JudgeDeps) -> Self {
        let (signals, received) = flume::unbounded();
        Self {
            signals,
            _task: smol::spawn(run(deps, received)),
        }
    }

    /// A turn started: the judge waits until it settles.
    pub fn hold(&self) {
        let _ = self.signals.try_send(Signal::TurnStarted);
    }

    /// A turn settled: the judge runs once the session stays idle.
    pub fn nudge(&self) {
        let _ = self.signals.try_send(Signal::TurnSettled);
    }
}

/// Runs a pass once the session stayed idle for [`IDLE_GRACE`], again when
/// its turns are next due, and never while a turn runs.
async fn run(deps: JudgeDeps, signals: Receiver<Signal>) {
    let mut wake = Some(IDLE_GRACE);
    loop {
        let signal = match wake {
            Some(after) => {
                future::or(async { Some(signals.recv_async().await) }, async {
                    Timer::after(after).await;
                    None
                })
                .await
            }
            None => Some(signals.recv_async().await),
        };
        wake = match signal {
            Some(Err(_)) => return,
            Some(Ok(Signal::TurnStarted)) => None,
            Some(Ok(Signal::TurnSettled)) => Some(IDLE_GRACE),
            None => pass(&deps).await.unwrap_or_else(|error| {
                warn!(%error, "efficiency tasks not settled");
                None
            }),
        };
    }
}

/// Judges what is ready and settles what closed, when no other process is,
/// and says when the session's turns are next due.
pub async fn pass(deps: &JudgeDeps) -> Result<Option<Duration>, SessionError> {
    if !recording() {
        return Ok(None);
    }
    let Some(_lease) = lease(&deps.state) else {
        return Ok(Some(IDLE_GRACE));
    };
    let decisions = deps.permissions.decisions();
    let confident = decisions.as_ref().map_or_else(
        || DecisionThresholds::default().task_outcome_confidence,
        |decisions| decisions.config().thresholds.task_outcome_confidence,
    );
    let decisions = decisions
        .filter(|decisions| decisions.enabled(&FEATURE))
        .map(|decisions| decisions.apart());
    let storing = decisions
        .as_ref()
        .is_some_and(|decisions| *decisions.mode(&FEATURE) == FeatureMode::Enforce);
    let state = deps.state.clone();
    let session = deps.session;
    let (store, own) = unblock(move || {
        let store = Efficiency::open(&state)?;
        let own = store.unsettled_in(session)?;
        Ok::<_, SessionError>((store, own))
    })
    .await?;
    let store = match decisions {
        Some(decisions) => {
            let ready: Vec<StoredTurn> = Assembly {
                now_ms: now_ms(),
                judging: true,
                confident,
            }
            .ready_to_judge(&own)
            .into_iter()
            .take(MAX_JUDGED_PER_PASS)
            .cloned()
            .collect();
            let asked = ask(&deps.state, ready).await;
            let context = |turn| {
                deps.permissions
                    .decision_context(json!({ CONTEXT_KEY: turn }))
            };
            judge(&decisions, &deps.events, context, storing, store, asked).await?
        }
        None => store,
    };
    unblock(move || settle(&store, session, storing, confident)).await
}

/// Settles the tasks the turns of `session` closed, judged when `judging`,
/// and those of sessions no judge waits for, and says when the turns of
/// `session` are next due. Labels below `confident` are uncertain.
fn settle(
    store: &Efficiency,
    session: SessionId,
    judging: bool,
    confident: f64,
) -> Result<Option<Duration>, SessionError> {
    let now_ms = now_ms();
    let (own, others): (Vec<StoredTurn>, Vec<StoredTurn>) = store
        .unsettled()?
        .into_iter()
        .partition(|turn| turn.record.session_id == session);
    let assembly = Assembly {
        now_ms,
        judging,
        confident,
    };
    let left = Assembly {
        now_ms,
        judging: false,
        confident,
    };
    let left_behind = left.left_behind(&others);
    let mut runs = HashMap::new();
    for turn in own.iter().chain(&left_behind) {
        if turn.record.invocation_id.is_none() {
            let children = store.children(turn.record.session_id, turn.record.prompt_id)?;
            runs.insert(turn.id, RunSpend::of(&children));
        }
    }
    let spent = |turn: &StoredTurn| runs.get(&turn.id).cloned().unwrap_or_default();
    let mut settlements = assembly.assemble(&own, spent);
    settlements.extend(left.assemble(&left_behind, spent));
    if !settlements.is_empty() {
        store.settle(&settlements, now_ms)?;
    }
    let settled: HashSet<i64> = settlements
        .iter()
        .flat_map(|settlement| {
            let (Settlement::Task { turns, .. } | Settlement::Skip { turns }) = settlement;
            turns.iter().copied()
        })
        .collect();
    Ok(assembly.next_due(own.iter().filter(|turn| !settled.contains(&turn.id))))
}

/// What the judge is asked about each of `turns`, `None` for a turn whose
/// session or prompt is gone.
async fn ask(state: &StateDir, turns: Vec<StoredTurn>) -> Vec<Asked> {
    let state = state.clone();
    unblock(move || {
        let mut sessions: HashMap<SessionId, Option<StoredSession>> = HashMap::new();
        turns
            .into_iter()
            .map(|turn| {
                let id = turn.record.session_id;
                let session = sessions
                    .entry(id)
                    .or_insert_with(|| load_stored_session(id, &state).ok());
                let asked = session
                    .as_ref()
                    .and_then(|session| question(session, &turn.record));
                (turn.id, asked)
            })
            .collect()
    })
    .await
}

/// Labels each turn of `asked`, keeping the labels when `storing`. A turn
/// with nothing to ask is marked judged with none; one the engine did not
/// answer stays for a later pass.
async fn judge(
    decisions: &Decisions,
    events: &EventSender,
    context: impl Fn(i64) -> DecisionContext,
    storing: bool,
    mut store: Efficiency,
    asked: Vec<Asked>,
) -> Result<Efficiency, SessionError> {
    let mut misses = 0;
    for (turn, asked) in asked {
        let labels = match asked {
            Some((state, questions)) => {
                let outcome = decisions
                    .evaluate(FEATURE, state.value(), questions, &context(turn))
                    .await;
                let Some(labels) = outcome.as_ref().and_then(labels_of) else {
                    file_spend(events, decisions);
                    misses += 1;
                    if misses >= MAX_MISSES {
                        break;
                    }
                    continue;
                };
                misses = 0;
                labels
            }
            None => Vec::new(),
        };
        let (cost, tokens) = file_spend(events, decisions);
        if !storing {
            info!(turn, ?labels, "efficiency labels (shadow)");
        }
        let kept = if storing { labels } else { Vec::new() };
        store = unblock(move || {
            store.record_judgement(turn, &kept, cost, tokens, now_ms())?;
            Ok::<_, SessionError>(store)
        })
        .await?;
    }
    Ok(store)
}

/// Tells the session what the judge spent since it last asked, which the
/// decision service already wrote to the usage ledger, and returns its cost,
/// `None` when any of it had no known price, and its tokens.
fn file_spend(events: &EventSender, decisions: &Decisions) -> (Option<f64>, u64) {
    let mut cost = Some(0.0);
    let mut tokens = 0;
    for ((provider, model), spent) in decisions.take_spend() {
        cost = cost.zip(spent.cost).map(|(sum, cost)| sum + cost);
        tokens += spent.usage.input
            + spent.usage.output
            + spent.usage.cache_read
            + spent.usage.cache_creation;
        events.try_send(AgentEvent::ModelUsage {
            usage: spent.usage,
            cost: spent.cost,
            billing: Billing::Api,
            provider,
            model,
            purpose: LedgerPurpose::Decision,
            provider_account: None,
        });
    }
    (cost, tokens)
}

/// The labels an answer gives, `None` when the engine gave none.
pub(crate) fn labels_of(outcome: &DecisionOutcome) -> Option<Vec<Label>> {
    let response = outcome.result.as_ref().ok()?;
    let labels: Vec<Label> = response
        .answers
        .iter()
        .filter_map(|(question, answer)| {
            let (label, probability) = match answer {
                Answer::Noul(NoulAnswer { noul }) if *noul >= EVEN => (YES.into(), *noul),
                Answer::Noul(NoulAnswer { noul }) => (NO.into(), 1.0 - noul),
                Answer::Choice(choice) => (
                    match question.as_str() {
                        SIZE => {
                            (SIZES.iter().position(|size| *size == choice.choice)? + 1).to_string()
                        }
                        _ => choice.choice.clone(),
                    },
                    choice
                        .probabilities
                        .get(&choice.choice)
                        .copied()
                        .unwrap_or(choice.confidence),
                ),
                Answer::Score(_) => return None,
            };
            Some(Label {
                question: question.clone(),
                label,
                probability,
            })
        })
        .collect();
    (!labels.is_empty()).then_some(labels)
}

/// What the judge is told of `turn` and asked about it, `None` when its
/// prompt is no longer in `session`.
fn question(
    session: &StoredSession,
    turn: &TurnRecord,
) -> Option<(DecisionState, &'static QuestionSet)> {
    let (items, questions) = match &turn.invocation_id {
        Some(invocation) => (
            session.subagent_messages().get(invocation)?.as_slice(),
            SUBAGENT_TASK.as_ref()?,
        ),
        None => (session.messages(), TASK_OUTCOME.as_ref()?),
    };
    let seen = TurnSeen::of(items, turn, turn.invocation_id.is_none())?;
    seen.decision_state().map(|state| (state, questions))
}

/// What the judge reads of a turn: the prompt that started it, its last
/// reply, the tools it called and how many failed, and, for a main turn, the
/// next prompt a person wrote.
#[derive(Debug, PartialEq)]
pub(crate) struct TurnSeen<'a> {
    pub(crate) prompt: &'a str,
    pub(crate) reply: &'a str,
    pub(crate) tools: Vec<&'a str>,
    pub(crate) tool_errors: u32,
    pub(crate) next_prompt: Option<Option<&'a str>>,
}

impl<'a> TurnSeen<'a> {
    /// The turn runs from its prompt to the next prompt that is not a nudge
    /// the session sent while the turn ran.
    fn of(items: &'a [HistoryItem], turn: &TurnRecord, with_next: bool) -> Option<Self> {
        let start = items
            .iter()
            .position(|item| item.group_id == turn.prompt_id)?;
        let end = items[start..]
            .iter()
            .position(|item| {
                item.group_id != turn.prompt_id
                    && matches!(&item.kind, HistoryItemKind::User { origin, .. } if *origin != UserOrigin::Synthetic)
            })
            .map_or(items.len(), |offset| start + offset);
        let group = &items[start..end];
        let prompt = group.iter().find_map(|item| match &item.kind {
            HistoryItemKind::User { text, .. } => Some(text.as_str()),
            _ => None,
        })?;
        let reply = group
            .iter()
            .rev()
            .find_map(|item| match &item.kind {
                HistoryItemKind::AssistantText {
                    text,
                    is_compaction_summary: false,
                    ..
                } => Some(text.as_str()),
                _ => None,
            })
            .unwrap_or_default();
        let mut tools = Vec::new();
        let mut tool_errors = 0;
        for item in group {
            match &item.kind {
                HistoryItemKind::ToolCall { name, .. } if tools.len() < MAX_TOOL_NAMES => {
                    tools.push(name.as_str())
                }
                HistoryItemKind::ToolResult { is_error: true, .. } => tool_errors += 1,
                _ => {}
            }
        }
        let next_prompt = with_next.then(|| {
            items[end..].iter().find_map(|item| match &item.kind {
                HistoryItemKind::User {
                    text,
                    origin: UserOrigin::Turn,
                    ..
                } => Some(text.as_str()),
                _ => None,
            })
        });
        Some(Self {
            prompt,
            reply,
            tools,
            tool_errors,
            next_prompt,
        })
    }

    /// The state with the longest excerpts that fit the decision state's bounds.
    pub(crate) fn decision_state(&self) -> Option<DecisionState> {
        EXCERPT_BYTES
            .iter()
            .find_map(|limit| DecisionState::new(&self.state(*limit)).ok())
    }

    /// The state with each text cut to `limit` bytes.
    fn state(&self, limit: usize) -> Value {
        let mut state = json!({
            "prompt": redacted_excerpt(self.prompt, limit),
            "reply": redacted_tail(self.reply, limit),
            "tools": self.tools,
            "tool_errors": self.tool_errors,
        });
        if let Some(next) = self.next_prompt {
            state["next_prompt"] = json!(next.map(|next| redacted_excerpt(next, limit)));
        }
        state
    }
}

/// The end of `text`, redacted and at most `limit` bytes. The raw text is cut
/// on whitespace first so redaction sees whole words.
fn redacted_tail(text: &str, limit: usize) -> String {
    let cut = text.ceil_char_boundary(text.len().saturating_sub(limit));
    let raw = if cut > 0 {
        text[cut..]
            .split_once(char::is_whitespace)
            .map_or("", |(_, rest)| rest)
    } else {
        text
    };
    let excerpt = redact_decision_text(raw);
    excerpt[excerpt.ceil_char_boundary(excerpt.len().saturating_sub(limit))..].to_owned()
}

/// Holds the state directory's judge lease until dropped, `None` while
/// another process holds it.
fn lease(state: &StateDir) -> Option<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(state.path().join(LEASE_FILE))
        .inspect_err(|error| warn!(%error, "efficiency judge lease unavailable"))
        .ok()?;
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(TryLockError::WouldBlock) => None,
        Err(TryLockError::Error(error)) => {
            warn!(%error, "efficiency judge lease unavailable");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Instant;

    use async_trait::async_trait;
    use caudra_config::decisions::{
        DecisionEndpoint, DecisionFeatures, DecisionProtocol, DecisionsConfig, FeatureMode,
    };
    use caudra_decision::{
        Answer, ChoiceAnswer, DecisionEngine, DecisionError, DecisionRequest, DecisionResponse,
        NoulAnswer, QuestionType, Usage,
    };
    use caudra_providers::{HistoryItem, HistoryItemKind, UserOrigin};
    use caudra_storage::StateDir;
    use caudra_storage::efficiency::{Efficiency, Label, NO, TurnEnd, TurnOrigin, TurnRecord, YES};
    use caudra_storage::id::{ItemId, MessageId, SessionId};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{Asked, EXCERPT_BYTES, TurnSeen, judge, redacted_tail};
    use crate::EventSender;
    use crate::decisions::questions::TASK_OUTCOME;
    use crate::decisions::{DecisionContext, DecisionState, Decisions};
    use crate::efficiency::tasks::{
        CODE_CHANGES, ENDING, LONG_CONTEXT, MULTI_STEP, NEXT_PROMPT, RECALL, SIZE, TASK_TYPE,
        TOOL_USE, WRITING,
    };

    const ENGINE_URL: &str = "http://127.0.0.1:1";
    const START: u64 = 10_000_000;
    const TURN_MS: u64 = 60_000;
    const SURE: f64 = 0.9;
    const TOKENS: u64 = 2;
    const PROMPT: &str = "The login test flakes, fix it.";
    const REPLY: &str = "Fixed the race and added a test.";
    const TOOL: &str = "file_edit";
    const NEXT: &str = "Thanks, commit this.";
    const ANSWERS: [(&str, &str); 4] = [
        (NEXT_PROMPT, "acceptance"),
        (ENDING, "finished"),
        (TASK_TYPE, "bug_fix"),
        (SIZE, "large"),
    ];
    const LARGE: &str = "4";
    const ALL_TIME_MS: u64 = i64::MAX as u64;

    /// Answers every question with the choice [`ANSWERS`] names and every
    /// yes or no question with a no, but for [`CODE_CHANGES`], or fails.
    struct Engine {
        answers: bool,
    }

    #[async_trait]
    impl DecisionEngine for Engine {
        async fn decide(
            &self,
            request: &DecisionRequest,
            _deadline: Instant,
        ) -> Result<DecisionResponse, DecisionError> {
            if !self.answers {
                return Err(DecisionError::Unreachable);
            }
            let answers = ANSWERS
                .iter()
                .filter_map(|(name, choice)| {
                    let options = request
                        .questions
                        .get(*name)?
                        .criteria
                        .as_ref()?
                        .as_object()?;
                    let rest = (1.0 - SURE) / (options.len() - 1) as f64;
                    let answer = ChoiceAnswer {
                        choice: (*choice).into(),
                        probabilities: options
                            .keys()
                            .map(|option| {
                                let probability = if option == choice { SURE } else { rest };
                                (option.clone(), probability)
                            })
                            .collect::<BTreeMap<_, _>>(),
                        confidence: SURE,
                    };
                    Some(((*name).into(), Answer::Choice(answer)))
                })
                .chain(
                    request
                        .questions
                        .iter()
                        .filter(|(_, question)| question.kind == QuestionType::Noul)
                        .map(|(name, _)| {
                            let noul = if name == CODE_CHANGES {
                                SURE
                            } else {
                                1.0 - SURE
                            };
                            (name.clone(), Answer::Noul(NoulAnswer { noul }))
                        }),
                )
                .collect();
            Ok(DecisionResponse {
                model: request.model.clone(),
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

    struct Fixture {
        _root: TempDir,
        state: StateDir,
        store: Efficiency,
        turn: i64,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(root.path().into());
        let store = Efficiency::open(&state).unwrap();
        store.append(&record()).unwrap();
        let turn = store.unsettled().unwrap()[0].id;
        Fixture {
            _root: root,
            state,
            store,
            turn,
        }
    }

    fn decisions(state: &StateDir, answers: bool) -> Decisions {
        let mut config = DecisionsConfig {
            endpoint: Some(DecisionEndpoint::new(
                DecisionProtocol::TypeSafe.as_str(),
                DecisionProtocol::TypeSafe,
                ENGINE_URL.parse().unwrap(),
            )),
            features: DecisionFeatures::OFF,
            ..Default::default()
        };
        config.features.task_outcome = FeatureMode::Enforce;
        Decisions::with_engine(config, state, Engine { answers }).unwrap()
    }

    fn asked(turn: i64) -> Asked {
        let state = json!({ "prompt": PROMPT, "reply": REPLY, "next_prompt": NEXT });
        (
            turn,
            Some((
                DecisionState::new(&state).unwrap(),
                TASK_OUTCOME.as_ref().unwrap(),
            )),
        )
    }

    fn run(fixture: Fixture, answers: bool, storing: bool, asked: Asked) -> Efficiency {
        let decisions = decisions(&fixture.state, answers);
        let (events, _received) = flume::unbounded();
        smol::block_on(judge(
            &decisions,
            &EventSender::new(events, 0),
            |_| DecisionContext::default(),
            storing,
            fixture.store,
            vec![asked],
        ))
        .unwrap()
    }

    fn label(question: &str, label: &str) -> Label {
        Label {
            question: question.into(),
            label: label.into(),
            probability: SURE,
        }
    }

    #[test_case(true, vec![label(CODE_CHANGES, YES), label(ENDING, "finished"), label(LONG_CONTEXT, NO), label(MULTI_STEP, NO), label(NEXT_PROMPT, "acceptance"), label(RECALL, NO), label(SIZE, LARGE), label(TASK_TYPE, "bug_fix"), label(TOOL_USE, NO), label(WRITING, NO)]; "enforce_keeps_the_labels")]
    #[test_case(false, Vec::new(); "shadow_keeps_none")]
    fn an_answered_turn_is_judged_and_its_spend_counted(storing: bool, expected: Vec<Label>) {
        let fixture = fixture();
        let turn = fixture.turn;

        let store = run(fixture, true, storing, asked(turn));

        let stored = &store.unsettled().unwrap()[0];
        assert!(stored.judged_at_ms.is_some());
        assert_eq!(stored.labels, expected);
        assert_eq!(store.judge_spend(0, ALL_TIME_MS).unwrap().tokens, TOKENS);
    }

    #[test]
    fn a_turn_the_engine_did_not_answer_waits_for_a_later_pass() {
        let fixture = fixture();
        let turn = fixture.turn;

        let store = run(fixture, false, true, asked(turn));

        assert_eq!(store.unsettled().unwrap()[0].judged_at_ms, None);
    }

    #[test]
    fn a_turn_with_nothing_to_ask_is_judged_with_no_labels() {
        let fixture = fixture();
        let turn = fixture.turn;

        let store = run(fixture, true, true, (turn, None));

        let stored = &store.unsettled().unwrap()[0];
        assert!(stored.judged_at_ms.is_some());
        assert!(stored.labels.is_empty());
    }

    fn item(group: MessageId, kind: Value) -> HistoryItem {
        HistoryItem {
            id: ItemId::generate(),
            parent_id: None,
            supersedes: None,
            stands_for: None,
            group_id: group,
            kind: serde_json::from_value::<HistoryItemKind>(kind).unwrap(),
        }
    }

    fn user(text: &str, origin: UserOrigin) -> HistoryItem {
        item(
            MessageId::generate(),
            json!({ "type": "user", "text": text, "origin": origin }),
        )
    }

    fn assistant(group: MessageId, text: &str) -> HistoryItem {
        item(
            group,
            json!({ "type": "assistant_text", "text": text, "state": "complete" }),
        )
    }

    #[test]
    fn the_judge_sees_the_turns_prompt_last_reply_tools_and_the_next_prompt_a_person_wrote() {
        let prompt = user(PROMPT, UserOrigin::Turn);
        let reply = MessageId::generate();
        let items = [
            prompt.clone(),
            assistant(reply, "Looking."),
            user("Update the todo list.", UserOrigin::Synthetic),
            item(
                reply,
                json!({ "type": "tool_call", "call_id": "1", "name": TOOL, "input": {} }),
            ),
            item(
                MessageId::generate(),
                json!({ "type": "tool_result", "call_id": "1", "content": "", "is_error": true }),
            ),
            assistant(MessageId::generate(), REPLY),
            user("A background task finished.", UserOrigin::Observation),
            assistant(MessageId::generate(), "Noted."),
            user(NEXT, UserOrigin::Turn),
        ];
        let turn = TurnRecord {
            prompt_id: prompt.group_id,
            ..record()
        };

        let state = TurnSeen::of(&items, &turn, true)
            .unwrap()
            .state(EXCERPT_BYTES[0]);

        assert_eq!(
            state,
            json!({
                "prompt": PROMPT,
                "reply": REPLY,
                "tools": [TOOL],
                "tool_errors": 1,
                "next_prompt": NEXT,
            })
        );
    }

    #[test]
    fn a_long_turn_is_cut_to_fit_the_decision_state() {
        let long = "word ".repeat(2_000);
        let prompt = user(&long, UserOrigin::Turn);
        let items = [
            prompt.clone(),
            assistant(MessageId::generate(), &long),
            user(&long, UserOrigin::Turn),
        ];
        let turn = TurnRecord {
            prompt_id: prompt.group_id,
            ..record()
        };
        let seen = TurnSeen::of(&items, &turn, true).unwrap();

        let fits = EXCERPT_BYTES
            .iter()
            .any(|limit| DecisionState::new(&seen.state(*limit)).is_ok());

        assert!(fits);
    }

    #[test_case("alpha beta gamma", 8 => "gamma" ; "from_the_first_whole_word")]
    #[test_case("short", 8 => "short" ; "whole_when_it_fits")]
    fn the_reply_tail_starts_on_a_whole_word(text: &str, limit: usize) -> String {
        redacted_tail(text, limit)
    }

    fn record() -> TurnRecord {
        TurnRecord {
            session_id: SessionId::generate(),
            prompt_id: MessageId::generate(),
            invocation_id: None,
            parent_prompt: None,
            started_at_ms: START,
            ended_at_ms: START + TURN_MS,
            cwd: String::new(),
            origin: TurnOrigin::User,
            end: TurnEnd::Finished,
            tool_calls: 0,
            tool_errors: 0,
            wrote_files: false,
            models: Vec::new(),
        }
    }
}
