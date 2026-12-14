//! The built-in question sets, embedded from `questions/*.json` and parsed
//! once. A set keeps its id when its wording changes; the content hash that
//! `QuestionSet` computes is its version.

use std::sync::LazyLock;

use caudra_decision::{QuestionSet, Questions};

use crate::efficiency::tasks::{CAPABILITIES, SIZE, TASK_TYPE};

pub(crate) static PERMISSION: LazyLock<Option<QuestionSet>> =
    LazyLock::new(|| embedded("permission.v1", include_str!("questions/permission.json")));
pub(crate) static SHELL_EFFECT: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "shell_effect.v1",
        include_str!("questions/shell_effect.json"),
    )
});
pub(crate) static CONTENT: LazyLock<Option<QuestionSet>> =
    LazyLock::new(|| embedded("content.v1", include_str!("questions/content.json")));
/// The content questions, and whether peer mail needs anything from its
/// reader.
pub(crate) static MAIL: LazyLock<Option<QuestionSet>> =
    LazyLock::new(|| embedded("mail.v1", include_str!("questions/mail.json")));
pub(crate) static GOAL: LazyLock<Option<QuestionSet>> =
    LazyLock::new(|| embedded("goal.v1", include_str!("questions/goal.json")));
pub(crate) static SUBAGENT: LazyLock<Option<QuestionSet>> =
    LazyLock::new(|| embedded("subagent.v1", include_str!("questions/subagent.json")));
pub(crate) static QUESTION_TOOL_NUDGE: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "question_tool_nudge.v1",
        include_str!("questions/question_tool_nudge.json"),
    )
});

pub(crate) static MEMORY_NUDGE: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "memory_nudge.v1",
        include_str!("questions/memory_nudge.json"),
    )
});

pub(crate) static LEARNING_SALIENCE: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "learning_salience.v1",
        include_str!("questions/learning_salience.json"),
    )
});

/// The choices every note has; [`super::memory_placement::questions`]
/// describes them and adds one per visible shared collection.
pub(crate) static MEMORY_PLACEMENT: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "memory_placement.v1",
        include_str!("questions/memory_placement.json"),
    )
});

pub(crate) static MEMORY_VOLATILITY: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "memory_volatility.v1",
        include_str!("questions/memory_volatility.json"),
    )
});

pub(crate) static MEMORY_STILL_TRUE: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "memory_still_true.v1",
        include_str!("questions/memory_still_true.json"),
    )
});

/// How two notes a dream rereads together relate. Write-time duplicate advice
/// reranks under the `memory_duplicates` set; this choice is its second
/// version.
pub(crate) static MEMORY_DUPLICATES: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "memory_duplicates.v2",
        include_str!("questions/memory_duplicates.json"),
    )
});

pub(crate) static SKILL_CANDIDATE: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    embedded(
        "skill_candidate.v1",
        include_str!("questions/skill_candidate.json"),
    )
});

pub(crate) static TODO_NUDGE: LazyLock<Option<QuestionSet>> =
    LazyLock::new(|| embedded("todo_nudge.v1", include_str!("questions/todo_nudge.json")));

const TASK_OUTCOME_JSON: &str = include_str!("questions/task_outcome.json");
pub(crate) static TASK_OUTCOME: LazyLock<Option<QuestionSet>> =
    LazyLock::new(|| embedded("task_outcome.v1", TASK_OUTCOME_JSON));
/// What a subagent run's first turn is asked: the kind and size of its task,
/// and what it needed of its model.
pub(crate) static SUBAGENT_TASK: LazyLock<Option<QuestionSet>> = LazyLock::new(|| {
    let mut questions: Questions = serde_json::from_str(TASK_OUTCOME_JSON).ok()?;
    questions.retain(|name, _| {
        [TASK_TYPE, SIZE]
            .iter()
            .chain(&CAPABILITIES)
            .any(|kept| kept == name)
    });
    QuestionSet::new("task_outcome.subagent.v1", questions).ok()
});

fn embedded(id: &str, json: &str) -> Option<QuestionSet> {
    QuestionSet::new(id, serde_json::from_str(json).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use caudra_decision::QuestionType;
    use test_case::test_case;

    use super::{
        CONTENT, GOAL, LEARNING_SALIENCE, LazyLock, MAIL, MEMORY_DUPLICATES, MEMORY_NUDGE,
        MEMORY_PLACEMENT, MEMORY_STILL_TRUE, MEMORY_VOLATILITY, PERMISSION, QUESTION_TOOL_NUDGE,
        QuestionSet, SHELL_EFFECT, SKILL_CANDIDATE, SUBAGENT, SUBAGENT_TASK, TASK_OUTCOME,
        TODO_NUDGE,
    };
    use crate::agent::GOAL_MET_QUESTION;
    use crate::agent::subagent::DIFFICULTY_QUESTION;
    use crate::decisions::content::{ADDRESSED_TO_AGENT, INJECTION, NEEDS_NOTHING};
    use crate::decisions::learning_salience::QUESTION as SALIENCE;
    use crate::decisions::memory_dream::{RELATION, STILL_TRUE, VOLATILE};
    use crate::decisions::memory_nudge::QUESTION as CORRECTION;
    use crate::decisions::memory_placement::QUESTION as PLACEMENT;
    use crate::decisions::permission::FLAGS;
    use crate::decisions::question_tool_nudge::QUESTION;
    use crate::decisions::shell_effect::{CHANGES_SYSTEM, WRITES};
    use crate::decisions::skill_candidate::QUESTION as SKILL;
    use crate::decisions::todo_nudge::QUESTION as TODO_LIST;
    use crate::efficiency::tasks::{CAPABILITIES, ENDING, NEXT_PROMPT, SIZE, TASK_TYPE};

    const SET_INVALID: &str = "an embedded question set failed to parse";

    #[test_case(&PERMISSION, &FLAGS.map(|flag| (flag, QuestionType::Noul)); "permission")]
    #[test_case(&SHELL_EFFECT, &[(WRITES, QuestionType::Noul), (CHANGES_SYSTEM, QuestionType::Noul)]; "shell_effect")]
    #[test_case(&CONTENT, &[(INJECTION, QuestionType::Noul), (ADDRESSED_TO_AGENT, QuestionType::Noul)]; "content")]
    #[test_case(&MAIL, &[(INJECTION, QuestionType::Noul), (ADDRESSED_TO_AGENT, QuestionType::Noul), (NEEDS_NOTHING, QuestionType::Noul)]; "mail")]
    #[test_case(&GOAL, &[(GOAL_MET_QUESTION, QuestionType::Noul)]; "goal")]
    #[test_case(&SUBAGENT, &[(DIFFICULTY_QUESTION, QuestionType::Score)]; "subagent")]
    #[test_case(&QUESTION_TOOL_NUDGE, &[(QUESTION, QuestionType::Noul)]; "question_tool_nudge")]
    #[test_case(&MEMORY_NUDGE, &[(CORRECTION, QuestionType::Noul)]; "memory_nudge")]
    #[test_case(&LEARNING_SALIENCE, &[(SALIENCE, QuestionType::Score)]; "learning_salience")]
    #[test_case(&MEMORY_PLACEMENT, &[(PLACEMENT, QuestionType::Choice)]; "memory_placement")]
    #[test_case(&MEMORY_VOLATILITY, &[(VOLATILE, QuestionType::Noul)]; "memory_volatility")]
    #[test_case(&MEMORY_STILL_TRUE, &[(STILL_TRUE, QuestionType::Choice)]; "memory_still_true")]
    #[test_case(&MEMORY_DUPLICATES, &[(RELATION, QuestionType::Choice)]; "memory_duplicates")]
    #[test_case(&SKILL_CANDIDATE, &[(SKILL, QuestionType::Noul)]; "skill_candidate")]
    #[test_case(&TODO_NUDGE, &[(TODO_LIST, QuestionType::Noul)]; "todo_nudge")]
    #[test_case(&TASK_OUTCOME, &[(NEXT_PROMPT, QuestionType::Choice), (ENDING, QuestionType::Choice), (TASK_TYPE, QuestionType::Choice), (SIZE, QuestionType::Choice)]; "task_outcome")]
    #[test_case(&SUBAGENT_TASK, &[(TASK_TYPE, QuestionType::Choice), (SIZE, QuestionType::Choice)]; "subagent_task")]
    fn every_embedded_question_set_is_valid(
        set: &LazyLock<Option<QuestionSet>>,
        required: &[(&str, QuestionType)],
    ) {
        set.as_ref()
            .expect(SET_INVALID)
            .validate_required(required)
            .unwrap();
    }

    #[test_case(&TASK_OUTCOME; "task_outcome")]
    #[test_case(&SUBAGENT_TASK; "subagent_task")]
    fn every_task_set_asks_each_capability_as_yes_or_no(set: &LazyLock<Option<QuestionSet>>) {
        set.as_ref()
            .expect(SET_INVALID)
            .validate_required(&CAPABILITIES.map(|capability| (capability, QuestionType::Noul)))
            .unwrap();
    }
}
