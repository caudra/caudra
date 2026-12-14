//! Turns into tasks: a person's request and the turns that correct or
//! continue it, and each subagent run on its own. Hard signals of how a turn
//! went decide before the judge's labels, and the labels before defaults.

use std::collections::BTreeMap;
use std::mem;
use std::time::Duration;

use caudra_storage::efficiency::{
    CloseReason, Label, ModelUse, NO, OutcomeSource, Settlement, StoredTurn, TaskKind, TaskOutcome,
    TaskRecord, TaskType, TurnEnd, TurnOrigin, UsagePurpose, YES,
};

/// A task whose last turn ended this long ago, with no prompt since, is
/// over.
pub const TASK_QUIET: Duration = Duration::from_secs(30 * 60);
/// How long a task waits for the judge before defaults stand in.
pub const JUDGE_PATIENCE: Duration = Duration::from_secs(24 * 60 * 60);
/// The share of a task's output its main model must write, else the task is
/// mixed.
pub const DRIVER_SHARE: f64 = 0.8;

pub const NEXT_PROMPT: &str = "next_prompt";
pub const ENDING: &str = "ending";
pub const TASK_TYPE: &str = "task_type";
pub const SIZE: &str = "size";
pub const NEW_REQUEST: &str = "new_request";
pub const CORRECTION: &str = "correction";
pub const CONTINUATION: &str = "continuation";
pub const ACCEPTANCE: &str = "acceptance";
pub const FINISHED: &str = "finished";
pub const ASKED_QUESTION: &str = "asked_question";
pub const GAVE_UP: &str = "gave_up";
pub const STALLED: &str = "stalled";
pub const LONG_CONTEXT: &str = "long_context";
pub const RECALL: &str = "recall";
pub const MULTI_STEP: &str = "multi_step";
pub const TOOL_USE: &str = "tool_use";
pub const WRITING: &str = "writing";
pub const CODE_CHANGES: &str = "code_changes";
/// What a task asked of its model, each a yes or no question the judge
/// answers for every turn it judges.
pub const CAPABILITIES: [&str; 6] = [
    LONG_CONTEXT,
    RECALL,
    MULTI_STEP,
    TOOL_USE,
    WRITING,
    CODE_CHANGES,
];

/// The output a model wrote in a task, all of it and by thinking level.
type Written<'a> = (u64, BTreeMap<&'a str, u64>);

/// When assembly runs, whether a judge labels turns, and the probability
/// below which its labels are uncertain.
#[derive(Debug, Clone)]
pub struct Assembly {
    pub now_ms: u64,
    pub judging: bool,
    pub confident: f64,
}

impl Assembly {
    fn quiet(&self, turn: &StoredTurn) -> bool {
        self.elapsed(turn) >= TASK_QUIET.as_millis() as u64
    }

    fn elapsed(&self, turn: &StoredTurn) -> u64 {
        self.now_ms.saturating_sub(turn.record.ended_at_ms)
    }

    /// The judge has yet to label `turn` and may still.
    fn awaits_judge(&self, turn: &StoredTurn) -> bool {
        self.judging
            && turn.judged_at_ms.is_none()
            && turn.record.origin != TurnOrigin::Automatic
            && self.elapsed(turn) < JUDGE_PATIENCE.as_millis() as u64
    }

    /// The turns the judge can label now: a main turn once the prompt after
    /// it came or the session went quiet, a subagent run's first turn once
    /// the run ended.
    pub fn ready_to_judge<'a>(&self, turns: &'a [StoredTurn]) -> Vec<&'a StoredTurn> {
        let mut ready = Vec::new();
        for session in turns.chunk_by(|a, b| a.record.session_id == b.record.session_id) {
            let (main, runs) = split(session);
            for (index, turn) in main.iter().enumerate() {
                let followed = main[index + 1..]
                    .iter()
                    .any(|later| later.record.origin != TurnOrigin::Automatic);
                if self.awaits_judge(turn) && (followed || self.quiet(turn)) {
                    ready.push(*turn);
                }
            }
            for run in runs.values() {
                if let Some(first) = run.first().filter(|first| self.awaits_judge(first))
                    && self.run_ended(run)
                {
                    ready.push(*first);
                }
            }
        }
        ready
    }

    /// The turns of sessions whose every turn ended longer ago than the judge
    /// waits, which no judge labels any more and any session may settle.
    pub fn left_behind(&self, turns: &[StoredTurn]) -> Vec<StoredTurn> {
        turns
            .chunk_by(|a, b| a.record.session_id == b.record.session_id)
            .filter(|session| {
                session
                    .iter()
                    .all(|turn| self.elapsed(turn) >= JUDGE_PATIENCE.as_millis() as u64)
            })
            .flatten()
            .cloned()
            .collect()
    }

    /// How long until one of `turns` can next close or be judged, `None`
    /// when none waits on the clock.
    pub fn next_due<'a>(
        &self,
        turns: impl IntoIterator<Item = &'a StoredTurn>,
    ) -> Option<Duration> {
        turns
            .into_iter()
            .flat_map(|turn| {
                [TASK_QUIET, JUDGE_PATIENCE]
                    .map(|wait| turn.record.ended_at_ms + wait.as_millis() as u64)
            })
            .filter(|due| *due > self.now_ms)
            .min()
            .map(|due| Duration::from_millis(due - self.now_ms))
    }

    fn run_ended(&self, run: &[&StoredTurn]) -> bool {
        run.last()
            .is_some_and(|last| last.record.end != TurnEnd::Steered || self.quiet(last))
    }

    /// Settles every task `turns` closed, and the turns that belong to none.
    /// `subagent_cost` is what the subagent runs begun under a main turn
    /// spent.
    pub fn assemble(
        &self,
        turns: &[StoredTurn],
        subagent_cost: impl Fn(&StoredTurn) -> RunSpend,
    ) -> Vec<Settlement> {
        let mut settlements = Vec::new();
        for session in turns.chunk_by(|a, b| a.record.session_id == b.record.session_id) {
            let (main, runs) = split(session);
            self.settle_main(&main, &subagent_cost, &mut settlements);
            for run in runs.values() {
                self.settle_run(run, &mut settlements);
            }
        }
        settlements
    }

    fn settle_main(
        &self,
        turns: &[&StoredTurn],
        subagent_cost: &impl Fn(&StoredTurn) -> RunSpend,
        settlements: &mut Vec<Settlement>,
    ) {
        let mut open = OpenTask::default();
        let mut skipped = Vec::new();
        let mut waiting = false;
        for turn in turns {
            let Some(&last) = open.turns.last() else {
                match turn.record.origin {
                    TurnOrigin::Automatic => skipped.push(turn.id),
                    TurnOrigin::User | TurnOrigin::Steer => open.turns.push(turn),
                }
                continue;
            };
            match turn.record.origin {
                TurnOrigin::Automatic => {
                    open.turns.push(turn);
                    continue;
                }
                TurnOrigin::Steer => {
                    open.turns.push(turn);
                    open.corrections += 1;
                    continue;
                }
                TurnOrigin::User => {}
            }
            match self.follow_up(last, open.judged(last)) {
                FollowUp::Wait => {
                    waiting = true;
                    break;
                }
                FollowUp::Same {
                    correction,
                    uncertain,
                } => {
                    open.turns.push(turn);
                    open.corrections += u32::from(correction);
                    open.uncertain |= uncertain;
                }
                FollowUp::New {
                    acceptance,
                    uncertain,
                } => {
                    let closed = mem::replace(
                        &mut open,
                        OpenTask {
                            turns: vec![turn],
                            ..OpenTask::default()
                        },
                    );
                    settlements.push(closed.close(
                        CloseReason::NewRequest,
                        (acceptance, uncertain),
                        self.confident,
                        subagent_cost,
                    ));
                }
            }
        }
        if !skipped.is_empty() {
            settlements.push(Settlement::Skip { turns: skipped });
        }
        let Some(&last) = open.turns.last().filter(|_| !waiting) else {
            return;
        };
        let undecided = last.record.end == TurnEnd::Finished
            && last.rewound_at_ms.is_none()
            && self.awaits_judge(open.judged(last));
        if self.quiet(last) && !undecided {
            settlements.push(open.close(
                CloseReason::Quiet,
                (None, false),
                self.confident,
                subagent_cost,
            ));
        }
    }

    fn settle_run(&self, run: &[&StoredTurn], settlements: &mut Vec<Settlement>) {
        let Some(first) = run.first() else {
            return;
        };
        if !self.run_ended(run) || self.awaits_judge(first) {
            return;
        }
        let corrections = run
            .iter()
            .filter(|turn| turn.record.origin == TurnOrigin::Steer)
            .count();
        let last = run[run.len() - 1];
        let outcome = match last.rewound_at_ms.is_none() && last.record.end == TurnEnd::Finished {
            true => TaskOutcome::Succeeded,
            false => TaskOutcome::Abandoned,
        };
        let task = OpenTask {
            turns: run.to_vec(),
            corrections: u32::try_from(corrections).unwrap_or(u32::MAX),
            uncertain: false,
        };
        settlements.push(task.settle(
            TaskKind::Subagent,
            CloseReason::RunEnded,
            (outcome, OutcomeSource::Signal, false),
            RunSpend::default(),
        ));
    }

    /// What the prompt after `last` meant for `last`'s task, by the signals
    /// of `last` and then the labels of `judged`, the task's last turn a
    /// person started.
    fn follow_up<'a>(&self, last: &StoredTurn, judged: &'a StoredTurn) -> FollowUp<'a> {
        if last.rewound_at_ms.is_some()
            || matches!(last.record.end, TurnEnd::Cancelled | TurnEnd::Steered)
        {
            return FollowUp::Same {
                correction: true,
                uncertain: false,
            };
        }
        if last.record.end != TurnEnd::Finished {
            return FollowUp::New {
                acceptance: None,
                uncertain: false,
            };
        }
        if let Some(label) = label(judged, NEXT_PROMPT) {
            let uncertain = label.probability < self.confident;
            return match label.label.as_str() {
                CORRECTION => FollowUp::Same {
                    correction: true,
                    uncertain,
                },
                CONTINUATION => FollowUp::Same {
                    correction: false,
                    uncertain,
                },
                ACCEPTANCE => FollowUp::New {
                    acceptance: Some(label),
                    uncertain,
                },
                _ => FollowUp::New {
                    acceptance: None,
                    uncertain,
                },
            };
        }
        if self.awaits_judge(judged) {
            return FollowUp::Wait;
        }
        FollowUp::New {
            acceptance: None,
            uncertain: true,
        }
    }
}

/// What the subagent runs begun under a turn spent.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunSpend {
    pub cost: f64,
    pub unpriced: u32,
    pub subscription: bool,
}

impl RunSpend {
    pub fn of(turns: &[StoredTurn]) -> Self {
        turns
            .iter()
            .flat_map(|turn| &turn.record.models)
            .map(|used| Self {
                cost: used.cost,
                unpriced: used.unpriced,
                subscription: used.subscription,
            })
            .fold(Self::default(), Self::plus)
    }

    fn plus(self, other: Self) -> Self {
        Self {
            cost: self.cost + other.cost,
            unpriced: self.unpriced + other.unpriced,
            subscription: self.subscription || other.subscription,
        }
    }
}

enum FollowUp<'a> {
    Wait,
    Same {
        correction: bool,
        uncertain: bool,
    },
    New {
        acceptance: Option<&'a Label>,
        uncertain: bool,
    },
}

#[derive(Default)]
struct OpenTask<'a> {
    turns: Vec<&'a StoredTurn>,
    corrections: u32,
    uncertain: bool,
}

impl<'a> OpenTask<'a> {
    /// The task's last turn a person started, which holds the judge's labels.
    fn judged(&self, last: &'a StoredTurn) -> &'a StoredTurn {
        self.turns
            .iter()
            .rev()
            .find(|turn| turn.record.origin != TurnOrigin::Automatic)
            .copied()
            .unwrap_or(last)
    }

    fn close(
        self,
        reason: CloseReason,
        (acceptance, uncertain): (Option<&Label>, bool),
        confident: f64,
        subagent_cost: &impl Fn(&StoredTurn) -> RunSpend,
    ) -> Settlement {
        let last = self.turns[self.turns.len() - 1];
        let (outcome, source, outcome_uncertain) = outcome(last, acceptance, confident);
        let spent_by_runs = self
            .turns
            .iter()
            .map(|turn| subagent_cost(turn))
            .fold(RunSpend::default(), RunSpend::plus);
        self.settle(
            TaskKind::Main,
            reason,
            (outcome, source, outcome_uncertain || uncertain),
            spent_by_runs,
        )
    }

    fn settle(
        self,
        kind: TaskKind,
        close_reason: CloseReason,
        (outcome, outcome_source, uncertain): (TaskOutcome, OutcomeSource, bool),
        runs: RunSpend,
    ) -> Settlement {
        let first = &self.turns[0].record;
        let last = &self.turns[self.turns.len() - 1].record;
        let uses = self.turns.iter().flat_map(|turn| &turn.record.models);
        let chat = || {
            uses.clone()
                .filter(|used| used.purpose == UsagePurpose::Chat)
        };
        let (provider, model, effort, mixed) = driver(chat());
        let labels_of = &self.turns[0];
        let mut task = TaskRecord {
            session_id: first.session_id,
            kind,
            started_at_ms: first.started_at_ms,
            closed_at_ms: last.ended_at_ms.max(first.started_at_ms),
            close_reason,
            outcome,
            outcome_source,
            confirmed: close_reason == CloseReason::NewRequest,
            uncertain: self.uncertain || uncertain,
            turns: u32::try_from(self.turns.len()).unwrap_or(u32::MAX),
            corrections: self.corrections,
            provider,
            model,
            effort,
            mixed,
            task_type: label(labels_of, TASK_TYPE)
                .and_then(|label| label.label.parse::<TaskType>().ok()),
            size: label(labels_of, SIZE).and_then(|label| label.label.parse().ok()),
            cwd: first.cwd.clone(),
            steps: chat().map(|used| used.steps).sum(),
            tool_calls: self.turns.iter().map(|turn| turn.record.tool_calls).sum(),
            tool_errors: self.turns.iter().map(|turn| turn.record.tool_errors).sum(),
            input: 0,
            cache_read: 0,
            cache_write: 0,
            output: 0,
            reasoning: 0,
            reasoning_estimated: Some(false),
            cost: runs.cost,
            unpriced: runs.unpriced,
            subscription: runs.subscription,
            subagent_cost: runs.cost,
            compaction_cost: 0.0,
            duration_ms: self
                .turns
                .iter()
                .map(|turn| {
                    turn.record
                        .ended_at_ms
                        .saturating_sub(turn.record.started_at_ms)
                })
                .sum(),
        };
        for used in uses {
            task.input += used.input;
            task.cache_read += used.cache_read;
            task.cache_write += used.cache_write;
            task.output += used.output;
            task.reasoning += used.reasoning;
            task.reasoning_estimated = task
                .reasoning_estimated
                .zip(used.reasoning_estimated)
                .map(|(task, used)| task || used);
            task.cost += used.cost;
            task.unpriced += used.unpriced;
            task.subscription |= used.subscription;
            if used.purpose == UsagePurpose::Compaction {
                task.compaction_cost += used.cost;
            }
        }
        Settlement::Task {
            task: Box::new(task),
            turns: self.turns.iter().map(|turn| turn.id).collect(),
        }
    }
}

/// How a task whose last turn is `last` went. A signal of the turn decides
/// first, then the judge, uncertain below `confident`, then the default that
/// a finished turn did the work.
fn outcome(
    last: &StoredTurn,
    acceptance: Option<&Label>,
    confident: f64,
) -> (TaskOutcome, OutcomeSource, bool) {
    if last.rewound_at_ms.is_some() || last.record.end != TurnEnd::Finished {
        return (TaskOutcome::Abandoned, OutcomeSource::Signal, false);
    }
    if let Some(label) = acceptance {
        return (
            TaskOutcome::Succeeded,
            OutcomeSource::Judge,
            label.probability < confident,
        );
    }
    match label(last, ENDING) {
        Some(label) => {
            let outcome = match label.label.as_str() {
                FINISHED => TaskOutcome::Succeeded,
                _ => TaskOutcome::Abandoned,
            };
            (outcome, OutcomeSource::Judge, label.probability < confident)
        }
        None => (TaskOutcome::Succeeded, OutcomeSource::Assumed, true),
    }
}

/// The provider, model and effort that wrote most of the output, and whether
/// they wrote too little of it to speak for the task.
fn driver<'a>(uses: impl Iterator<Item = &'a ModelUse>) -> (String, String, String, bool) {
    let mut written: BTreeMap<(&str, &str), Written> = BTreeMap::new();
    let mut total = 0;
    for used in uses {
        let weight = used.output.max(u64::from(used.steps));
        total += weight;
        let (model_weight, efforts) = written
            .entry((used.provider.as_str(), used.model.as_str()))
            .or_default();
        *model_weight += weight;
        *efforts.entry(used.effort.as_str()).or_default() += weight;
    }
    let Some(((provider, model), (weight, efforts))) =
        written.into_iter().max_by_key(|(_, (weight, _))| *weight)
    else {
        return (String::new(), String::new(), String::new(), false);
    };
    let effort = efforts
        .into_iter()
        .max_by_key(|(_, weight)| *weight)
        .map(|(effort, _)| effort)
        .unwrap_or_default();
    let mixed = (weight as f64) < DRIVER_SHARE * total as f64;
    (provider.into(), model.into(), effort.into(), mixed)
}

/// Whether a task needed each capability, from the labels of its turns: yes
/// when the judge said so at `confident` or above of any turn, no when it
/// said no that surely of every turn it answered for, and unknown otherwise.
pub fn capabilities(labels: &[Label], confident: f64) -> BTreeMap<&'static str, Option<bool>> {
    let sure =
        |label: &Label, answer: &str| label.label == answer && label.probability >= confident;
    CAPABILITIES
        .into_iter()
        .map(|capability| {
            let answers: Vec<&Label> = labels
                .iter()
                .filter(|label| label.question == capability)
                .collect();
            let needed = if answers.iter().any(|label| sure(label, YES)) {
                Some(true)
            } else if !answers.is_empty() && answers.iter().all(|label| sure(label, NO)) {
                Some(false)
            } else {
                None
            };
            (capability, needed)
        })
        .collect()
}

fn label<'a>(turn: &'a StoredTurn, question: &str) -> Option<&'a Label> {
    turn.labels.iter().find(|label| label.question == question)
}

/// A session's main turns, and its subagent turns by run.
fn split(session: &[StoredTurn]) -> (Vec<&StoredTurn>, BTreeMap<&str, Vec<&StoredTurn>>) {
    let mut main = Vec::new();
    let mut runs: BTreeMap<&str, Vec<&StoredTurn>> = BTreeMap::new();
    for turn in session {
        match &turn.record.invocation_id {
            Some(invocation) => runs.entry(invocation).or_default().push(turn),
            None => main.push(turn),
        }
    }
    (main, runs)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use caudra_storage::efficiency::{
        CloseReason, Label, ModelUse, NO, OutcomeSource, Settlement, StoredTurn, TaskKind,
        TaskOutcome, TaskRecord, TurnEnd, TurnOrigin, TurnRecord, UsagePurpose, YES,
    };
    use caudra_storage::id::{MessageId, SessionId};
    use test_case::test_case;

    use super::{
        ACCEPTANCE, Assembly, CAPABILITIES, CODE_CHANGES, CORRECTION, ENDING, FINISHED, GAVE_UP,
        JUDGE_PATIENCE, LONG_CONTEXT, NEW_REQUEST, NEXT_PROMPT, RunSpend, SIZE, STALLED,
        TASK_QUIET, TASK_TYPE, capabilities,
    };

    const PROVIDER: &str = "anthropic";
    const MODEL: &str = "opus";
    const OTHER_MODEL: &str = "sonnet";
    const EFFORT: &str = "high";
    const CWD: &str = "/work";
    const START: u64 = 10_000_000;
    const TURN_MS: u64 = 60_000;
    const OUTPUT: u64 = 1_000;
    const COST: f64 = 0.5;
    const RUN_COST: f64 = 0.25;
    const SURE: f64 = 0.95;
    const UNSURE: f64 = 0.6;
    const CONFIDENT: f64 = 0.8;
    const RUN: &str = "run-1";

    fn quiet_after(turns: &[StoredTurn]) -> u64 {
        turns.last().unwrap().record.ended_at_ms + TASK_QUIET.as_millis() as u64
    }

    fn used(model: &str, output: u64) -> ModelUse {
        ModelUse {
            purpose: UsagePurpose::Chat,
            provider: PROVIDER.into(),
            model: model.into(),
            effort: EFFORT.into(),
            subscription: false,
            steps: 2,
            input: 10,
            cache_read: 100,
            cache_write: 5,
            output,
            reasoning: 0,
            reasoning_estimated: Some(false),
            cost: COST,
            unpriced: 0,
        }
    }

    struct Turns {
        session: SessionId,
        turns: Vec<StoredTurn>,
    }

    impl Turns {
        fn new() -> Self {
            Self {
                session: SessionId::generate(),
                turns: Vec::new(),
            }
        }

        fn add(mut self, origin: TurnOrigin, end: TurnEnd, labels: &[(&str, &str, f64)]) -> Self {
            let started_at_ms = START + self.turns.len() as u64 * TURN_MS;
            self.turns.push(StoredTurn {
                id: self.turns.len() as i64 + 1,
                record: TurnRecord {
                    session_id: self.session,
                    prompt_id: MessageId::generate(),
                    invocation_id: None,
                    parent_prompt: None,
                    started_at_ms,
                    ended_at_ms: started_at_ms + TURN_MS / 2,
                    cwd: CWD.into(),
                    origin,
                    end,
                    tool_calls: 3,
                    tool_errors: 1,
                    wrote_files: false,
                    models: vec![used(MODEL, OUTPUT)],
                },
                rewound_at_ms: None,
                judged_at_ms: (!labels.is_empty()).then_some(started_at_ms + TURN_MS),
                labels: labels
                    .iter()
                    .map(|(question, label, probability)| Label {
                        question: (*question).into(),
                        label: (*label).into(),
                        probability: *probability,
                    })
                    .collect(),
            });
            self
        }

        fn user(self, end: TurnEnd, labels: &[(&str, &str, f64)]) -> Self {
            self.add(TurnOrigin::User, end, labels)
        }

        fn last(mut self, change: impl FnOnce(&mut StoredTurn)) -> Self {
            change(self.turns.last_mut().unwrap());
            self
        }
    }

    fn judged(
        next: &'static str,
        ending: &'static str,
        probability: f64,
    ) -> [(&'static str, &'static str, f64); 2] {
        [
            (NEXT_PROMPT, next, probability),
            (ENDING, ending, probability),
        ]
    }

    fn tasks(settlements: Vec<Settlement>) -> Vec<(TaskRecord, Vec<i64>)> {
        settlements
            .into_iter()
            .filter_map(|settlement| match settlement {
                Settlement::Task { task, turns } => Some((*task, turns)),
                Settlement::Skip { .. } => None,
            })
            .collect()
    }

    fn assemble(turns: &[StoredTurn], now_ms: u64, judging: bool) -> Vec<(TaskRecord, Vec<i64>)> {
        tasks(
            Assembly {
                now_ms,
                judging,
                confident: CONFIDENT,
            }
            .assemble(turns, |_| RunSpend::default()),
        )
    }

    /// Outcome, source, uncertain, confirmed, turns and corrections.
    fn verdict(task: &TaskRecord) -> (TaskOutcome, OutcomeSource, bool, bool, u32, u32) {
        (
            task.outcome,
            task.outcome_source,
            task.uncertain,
            task.confirmed,
            task.turns,
            task.corrections,
        )
    }

    #[test_case(judged(NEW_REQUEST, FINISHED, SURE), (TaskOutcome::Succeeded, OutcomeSource::Judge, false, true, 1, 0) ; "a_new_request_after_finished_work")]
    #[test_case(judged(ACCEPTANCE, GAVE_UP, SURE), (TaskOutcome::Succeeded, OutcomeSource::Judge, false, true, 1, 0) ; "acceptance_outweighs_the_ending")]
    #[test_case(judged(NEW_REQUEST, GAVE_UP, SURE), (TaskOutcome::Abandoned, OutcomeSource::Judge, false, true, 1, 0) ; "a_new_request_after_giving_up")]
    #[test_case(judged(NEW_REQUEST, FINISHED, UNSURE), (TaskOutcome::Succeeded, OutcomeSource::Judge, true, true, 1, 0) ; "unsure_labels_are_uncertain")]
    fn a_new_request_closes_the_task_before_it(
        labels: [(&str, &str, f64); 2],
        expected: (TaskOutcome, OutcomeSource, bool, bool, u32, u32),
    ) {
        let turns = Turns::new()
            .user(TurnEnd::Finished, &labels)
            .user(TurnEnd::Finished, &[]);

        let closed = assemble(&turns.turns, START, true);

        assert_eq!(closed.len(), 1);
        assert_eq!(verdict(&closed[0].0), expected);
        assert_eq!(closed[0].0.close_reason, CloseReason::NewRequest);
        assert_eq!(closed[0].1, [turns.turns[0].id]);
    }

    #[test_case(|turn: &mut StoredTurn| turn.rewound_at_ms = Some(START) ; "a_rewound_turn")]
    #[test_case(|turn: &mut StoredTurn| turn.record.end = TurnEnd::Cancelled ; "a_cancelled_turn")]
    #[test_case(|turn: &mut StoredTurn| turn.record.end = TurnEnd::Steered ; "a_steered_turn")]
    fn a_hard_signal_makes_the_next_prompt_a_correction_whatever_the_judge_said(
        signal: fn(&mut StoredTurn),
    ) {
        let turns = Turns::new()
            .user(TurnEnd::Finished, &judged(NEW_REQUEST, FINISHED, SURE))
            .last(signal)
            .user(TurnEnd::Finished, &judged(NEW_REQUEST, FINISHED, SURE))
            .user(TurnEnd::Finished, &[]);

        let closed = assemble(&turns.turns, START, true);

        assert_eq!(
            verdict(&closed[0].0),
            (
                TaskOutcome::Succeeded,
                OutcomeSource::Judge,
                false,
                true,
                2,
                1
            )
        );
    }

    #[test_case(TurnEnd::MaxSteps ; "out_of_steps")]
    #[test_case(TurnEnd::Error ; "an_error")]
    #[test_case(TurnEnd::Refusal ; "a_refusal")]
    #[test_case(TurnEnd::MaxTokens ; "out_of_tokens")]
    fn a_stalled_last_turn_abandons_the_task_whatever_the_judge_said(end: TurnEnd) {
        let turns = Turns::new()
            .user(end, &judged(NEW_REQUEST, FINISHED, SURE))
            .user(TurnEnd::Finished, &[]);

        let closed = assemble(&turns.turns, START, true);

        assert_eq!(
            verdict(&closed[0].0),
            (
                TaskOutcome::Abandoned,
                OutcomeSource::Signal,
                false,
                true,
                1,
                0
            )
        );
    }

    #[test]
    fn a_correction_keeps_the_task_open() {
        let turns = Turns::new()
            .user(TurnEnd::Finished, &judged(CORRECTION, STALLED, SURE))
            .user(TurnEnd::Finished, &judged(NEW_REQUEST, FINISHED, SURE))
            .user(TurnEnd::Finished, &[]);

        let closed = assemble(&turns.turns, START, true);

        assert_eq!(
            verdict(&closed[0].0),
            (
                TaskOutcome::Succeeded,
                OutcomeSource::Judge,
                false,
                true,
                2,
                1
            )
        );
        assert_eq!(closed[0].0.steps, 4);
        assert_eq!(closed[0].0.cost, 2.0 * COST);
    }

    #[test_case(Some(false), Some(false), Some(false) ; "reported_by_every_turn")]
    #[test_case(Some(false), Some(true), Some(true) ; "estimated_for_one_turn")]
    #[test_case(Some(true), None, None ; "a_turn_stored_before_estimates")]
    fn a_task_estimated_its_reasoning_when_any_turn_did_and_knows_it_only_when_every_turn_does(
        first: Option<bool>,
        second: Option<bool>,
        expected: Option<bool>,
    ) {
        let estimated = |estimated| {
            move |turn: &mut StoredTurn| turn.record.models[0].reasoning_estimated = estimated
        };
        let turns = Turns::new()
            .user(TurnEnd::Finished, &judged(CORRECTION, STALLED, SURE))
            .last(estimated(first))
            .user(TurnEnd::Finished, &judged(NEW_REQUEST, FINISHED, SURE))
            .last(estimated(second))
            .user(TurnEnd::Finished, &[]);

        let closed = assemble(&turns.turns, START, true);

        assert_eq!(closed[0].0.reasoning_estimated, expected);
    }

    #[test]
    fn a_task_closes_once_the_session_goes_quiet() {
        let turns = Turns::new().user(TurnEnd::Finished, &[(ENDING, FINISHED, SURE)]);
        let quiet = quiet_after(&turns.turns);

        assert!(assemble(&turns.turns, quiet - 1, true).is_empty());
        let closed = assemble(&turns.turns, quiet, true);

        assert_eq!(
            verdict(&closed[0].0),
            (
                TaskOutcome::Succeeded,
                OutcomeSource::Judge,
                false,
                false,
                1,
                0
            )
        );
        assert_eq!(closed[0].0.close_reason, CloseReason::Quiet);
    }

    #[test_case(true, START => 0 ; "waits_for_the_judge")]
    #[test_case(true, START + JUDGE_PATIENCE.as_millis() as u64 + 2 * TURN_MS => 2 ; "stops_waiting_once_patience_ran_out")]
    #[test_case(false, START => 1 ; "assumes_without_a_judge")]
    fn an_unjudged_turn_holds_its_task_while_the_judge_may_label_it(
        judging: bool,
        now_ms: u64,
    ) -> usize {
        let turns = Turns::new()
            .user(TurnEnd::Finished, &[])
            .user(TurnEnd::Finished, &[]);

        let closed = assemble(&turns.turns, now_ms, judging);

        for (task, _) in &closed {
            assert_eq!(
                (task.outcome, task.outcome_source, task.uncertain),
                (TaskOutcome::Succeeded, OutcomeSource::Assumed, true)
            );
        }
        closed.len()
    }

    #[test_case(OUTPUT, OUTPUT / 9 => (MODEL.to_owned(), false) ; "one_model_wrote_most")]
    #[test_case(OUTPUT, OUTPUT * 2 / 3 => (MODEL.to_owned(), true) ; "no_model_wrote_enough")]
    #[test_case(OUTPUT / 9, OUTPUT => (OTHER_MODEL.to_owned(), false) ; "the_other_model_wrote_most")]
    fn the_driver_is_the_model_that_wrote_most_of_the_output(
        main: u64,
        other: u64,
    ) -> (String, bool) {
        let turns = Turns::new()
            .user(TurnEnd::Finished, &[(ENDING, FINISHED, SURE)])
            .last(|turn| {
                turn.record.models = vec![used(MODEL, main), used(OTHER_MODEL, other)];
            });

        let closed = assemble(&turns.turns, quiet_after(&turns.turns), true);

        (closed[0].0.model.clone(), closed[0].0.mixed)
    }

    #[test]
    fn labels_of_the_first_turn_name_the_task_type_and_size() {
        let turns = Turns::new().user(
            TurnEnd::Finished,
            &[
                (ENDING, FINISHED, SURE),
                (TASK_TYPE, "bug_fix", SURE),
                (SIZE, "3", SURE),
            ],
        );

        let closed = assemble(&turns.turns, quiet_after(&turns.turns), true);

        assert_eq!(
            (
                closed[0].0.task_type.map(|kind| kind.as_str()),
                closed[0].0.size
            ),
            (Some("bug_fix"), Some(3))
        );
    }

    #[test]
    fn subagent_runs_are_tasks_and_their_cost_counts_toward_the_main_turn() {
        let mut turns = Turns::new().user(TurnEnd::Finished, &[(ENDING, FINISHED, SURE)]);
        let parent = turns.turns[0].record.prompt_id;
        for origin in [TurnOrigin::User, TurnOrigin::Steer] {
            turns = turns
                .add(origin, TurnEnd::Finished, &[(TASK_TYPE, "research", SURE)])
                .last(|turn| {
                    turn.record.invocation_id = Some(RUN.into());
                    turn.record.parent_prompt = Some(parent);
                });
        }
        turns.turns[1].record.end = TurnEnd::Steered;

        let closed = tasks(
            Assembly {
                now_ms: quiet_after(&turns.turns),
                judging: true,
                confident: CONFIDENT,
            }
            .assemble(&turns.turns, |turn| {
                if turn.record.prompt_id == parent {
                    RunSpend {
                        cost: RUN_COST,
                        unpriced: 1,
                        subscription: true,
                    }
                } else {
                    RunSpend::default()
                }
            }),
        );

        let kinds: Vec<_> = closed
            .iter()
            .map(|(task, turns)| (task.kind, task.corrections, task.subagent_cost, turns.len()))
            .collect();
        assert_eq!(
            kinds,
            [
                (TaskKind::Main, 0, RUN_COST, 1),
                (TaskKind::Subagent, 1, 0.0, 2)
            ]
        );
        assert_eq!(
            (
                closed[0].0.cost,
                closed[0].0.unpriced,
                closed[0].0.subscription
            ),
            (COST + RUN_COST, 1, true)
        );
    }

    #[test]
    fn the_label_of_the_last_turn_a_person_started_decides_past_automatic_turns() {
        let turns = Turns::new()
            .user(TurnEnd::Finished, &judged(CORRECTION, FINISHED, SURE))
            .add(TurnOrigin::Automatic, TurnEnd::Finished, &[])
            .user(TurnEnd::Finished, &judged(NEW_REQUEST, FINISHED, SURE))
            .user(TurnEnd::Finished, &[]);

        let closed = assemble(&turns.turns, START, true);

        assert_eq!(
            verdict(&closed[0].0),
            (
                TaskOutcome::Succeeded,
                OutcomeSource::Judge,
                false,
                true,
                3,
                1
            )
        );
    }

    #[test]
    fn only_sessions_whose_every_turn_outlived_the_judges_patience_are_left_behind() {
        let patience = JUDGE_PATIENCE.as_millis() as u64;
        let old = Turns::new().user(TurnEnd::Finished, &[]);
        let recent = Turns::new()
            .user(TurnEnd::Finished, &[])
            .last(|turn| turn.record.ended_at_ms += patience);
        let all: Vec<StoredTurn> = old.turns.iter().chain(&recent.turns).cloned().collect();
        let assembly = Assembly {
            now_ms: quiet_after(&old.turns) + patience,
            judging: false,
            confident: CONFIDENT,
        };

        assert_eq!(assembly.left_behind(&all), old.turns);
    }

    #[test_case(0 => Some(TASK_QUIET) ; "until_the_session_goes_quiet")]
    #[test_case(TASK_QUIET.as_millis() as u64 => Some(JUDGE_PATIENCE - TASK_QUIET) ; "until_the_judge_stops_waiting")]
    #[test_case(JUDGE_PATIENCE.as_millis() as u64 => None ; "never_once_both_passed")]
    fn a_turn_is_next_due_when_its_task_can_close(after_end_ms: u64) -> Option<Duration> {
        let turns = Turns::new().user(TurnEnd::Finished, &[]);
        let assembly = Assembly {
            now_ms: turns.turns[0].record.ended_at_ms + after_end_ms,
            judging: true,
            confident: CONFIDENT,
        };

        assembly.next_due(&turns.turns)
    }

    #[test]
    fn a_run_still_going_is_left_open() {
        let turns = Turns::new()
            .add(
                TurnOrigin::User,
                TurnEnd::Steered,
                &[(TASK_TYPE, "research", SURE)],
            )
            .last(|turn| turn.record.invocation_id = Some(RUN.into()));

        assert!(assemble(&turns.turns, START, true).is_empty());
    }

    #[test]
    fn an_automatic_turn_with_no_task_open_is_settled_into_none() {
        let turns = Turns::new().add(TurnOrigin::Automatic, TurnEnd::Finished, &[]);

        let settlements = Assembly {
            now_ms: START,
            judging: true,
            confident: CONFIDENT,
        }
        .assemble(&turns.turns, |_| RunSpend::default());

        assert_eq!(
            settlements,
            [Settlement::Skip {
                turns: vec![turns.turns[0].id]
            }]
        );
    }

    #[test]
    fn only_turns_the_judge_can_label_now_are_ready() {
        let turns = Turns::new()
            .user(TurnEnd::Finished, &[])
            .user(TurnEnd::Finished, &[(ENDING, FINISHED, SURE)])
            .user(TurnEnd::Finished, &[]);
        let assembly = Assembly {
            now_ms: START,
            judging: true,
            confident: CONFIDENT,
        };

        let ready: Vec<i64> = assembly
            .ready_to_judge(&turns.turns)
            .iter()
            .map(|turn| turn.id)
            .collect();

        assert_eq!(ready, [turns.turns[0].id]);
    }

    #[test_case(&[(YES, UNSURE), (YES, SURE), (NO, SURE)], Some(true); "any_confident_yes")]
    #[test_case(&[(NO, SURE), (NO, SURE)], Some(false); "every_answer_a_confident_no")]
    #[test_case(&[(NO, SURE), (NO, UNSURE)], None; "an_unsure_no_is_unknown")]
    #[test_case(&[(YES, UNSURE)], None; "an_unsure_yes_is_unknown")]
    #[test_case(&[], None; "never_asked")]
    fn a_task_needs_a_capability_when_any_turn_confidently_did(
        answers: &[(&str, f64)],
        expected: Option<bool>,
    ) {
        let label = |question: &str, (label, probability): (&str, f64)| Label {
            question: question.into(),
            label: label.into(),
            probability,
        };
        let labels: Vec<Label> = answers
            .iter()
            .map(|answer| label(LONG_CONTEXT, *answer))
            .chain([label(CODE_CHANGES, (YES, SURE))])
            .collect();

        let found = capabilities(&labels, CONFIDENT);

        assert_eq!(found.len(), CAPABILITIES.len());
        assert_eq!(found[LONG_CONTEXT], expected);
        assert_eq!(found[CODE_CHANGES], Some(true));
    }
}
