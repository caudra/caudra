//! Reminds the main agent to start a todo list once the work on a request has
//! grown past a few steps without one.
//!
//! Read from the transcript rather than counted in fields, because the agent
//! is rebuilt for every run while history outlives it, and a restored session
//! has to reach the same answer. The reminder itself marks the request as
//! reminded, so it goes in at most once per request.

use std::collections::{HashMap, HashSet};

use caudra_providers::{
    AutopilotMessageKind, AutopilotOrigin, HistoryItemKind, Message, MessageId, ToolNameAliases,
    UserOrigin,
};
use serde_json::Value;

use super::history::History;
use crate::AgentMode;
use crate::patch;
use crate::prompt::{EDITS_SLOT, ROUNDS_SLOT, TODO_NUDGE_OPEN, TODO_NUDGE_PROMPT};
use crate::tools::native::batch;
use crate::tools::{
    BATCH_TOOL_NAME, FILE_APPLY_PATCH_TOOL_NAME, FILE_EDIT_TOOL_NAME, FILE_WRITE_TOOL_NAME,
    TASK_TOOL_NAME, TODOWRITE_TOOL_NAME,
};

const FILE_PATH_FIELD: &str = "filePath";
const PATCH_TEXT_FIELD: &str = "patchText";
const MODE_FIELD: &str = "mode";
const PLAN_TASK_MODE: &str = "plan";
/// Changes must reach this many files, or each change one when fewer are
/// asked for, before the edit count alone calls for a list.
const MIN_TARGETS: usize = 2;

/// The counts that call for the reminder. Zero turns a count off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Gates {
    pub edits: u32,
    pub rounds: u32,
    /// The decision engine, advising, judged the request multi-step work,
    /// so a single change calls for the list.
    pub warranted: bool,
}

/// The reminder, and whether only the engine's judgement let it in.
#[derive(Debug)]
pub(super) struct Nudge {
    pub message: Message,
    pub advised: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Progress {
    edits: u32,
    targets: HashSet<String>,
    rounds: u32,
}

pub(super) fn reminder(
    history: &History,
    mode: &AgentMode,
    aliases: Option<&ToolNameAliases>,
    gates: &Gates,
) -> Option<Nudge> {
    if gates.edits == 0 && gates.rounds == 0 {
        return None;
    }
    let progress = progress(history, mode, aliases)?;
    let by_rounds = gates.rounds > 0 && progress.rounds >= gates.rounds;
    let by_edits = gates.edits > 0
        && progress.edits >= gates.edits
        && progress.targets.len() >= MIN_TARGETS.min(gates.edits as usize);
    let by_advice = gates.edits > 0 && gates.warranted && progress.edits > 0;
    (by_rounds || by_edits || by_advice).then(|| Nudge {
        message: render(&progress),
        advised: !by_rounds && !by_edits,
    })
}

/// What the agent did since the latest request, or `None` when there is no
/// request, the agent already touched its todo list, or it was reminded.
fn progress(
    history: &History,
    mode: &AgentMode,
    aliases: Option<&ToolNameAliases>,
) -> Option<Progress> {
    let mut calls = Vec::new();
    let mut results = HashMap::new();
    let mut seen = HashSet::new();
    let mut reached_request = false;
    for item in history.transcript().rev() {
        match &item.kind {
            HistoryItemKind::User {
                origin: UserOrigin::Turn,
                ..
            }
            | HistoryItemKind::User {
                autopilot_event:
                    Some(AutopilotOrigin {
                        kind: AutopilotMessageKind::Implement,
                        ..
                    }),
                ..
            } => {
                reached_request = true;
                break;
            }
            HistoryItemKind::User {
                origin: UserOrigin::Synthetic,
                text,
                ..
            } if text.starts_with(TODO_NUDGE_OPEN) => return None,
            HistoryItemKind::ToolCall {
                call_id,
                name,
                input,
                ..
            } if seen.insert(call_id.as_str()) => {
                let name = canonical(aliases, name);
                if touches_todos(name, input, aliases) {
                    return None;
                }
                calls.push((call_id.as_str(), name, input, item.group_id));
            }
            HistoryItemKind::ToolResult {
                call_id,
                content,
                is_error,
                refused_calls,
                ..
            } => {
                results
                    .entry(call_id.as_str())
                    .or_insert((content.as_str(), *is_error || !refused_calls.is_empty()));
            }
            _ => {}
        }
    }
    if !reached_request {
        return None;
    }
    let mut progress = Progress {
        rounds: u32::try_from(
            calls
                .iter()
                .map(|(.., group)| *group)
                .collect::<HashSet<MessageId>>()
                .len(),
        )
        .unwrap_or(u32::MAX),
        ..Progress::default()
    };
    for (call_id, name, input, _) in calls {
        let Some(&(content, false)) = results.get(call_id) else {
            continue;
        };
        if name == BATCH_TOOL_NAME {
            let children = batch::child_calls(input);
            if batch::every_child_succeeded(content, children.len()) {
                for (child, params) in &children {
                    progress.record(mode, canonical(aliases, child), params, call_id);
                }
            }
        } else {
            progress.record(mode, name, input, call_id);
        }
    }
    Some(progress)
}

impl Progress {
    /// Counts a successful call that changed something: a file it names, or
    /// work handed to a subagent, which stands for a target of its own.
    fn record(&mut self, mode: &AgentMode, name: &str, input: &Value, call_id: &str) {
        let field = |key: &str| input.get(key).and_then(Value::as_str);
        let targets: Vec<String> = match name {
            FILE_WRITE_TOOL_NAME | FILE_EDIT_TOOL_NAME => field(FILE_PATH_FIELD)
                .into_iter()
                .map(str::to_owned)
                .collect(),
            FILE_APPLY_PATCH_TOOL_NAME => field(PATCH_TEXT_FIELD)
                .map(patch::paths)
                .unwrap_or_default()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            TASK_TOOL_NAME
                if *mode == AgentMode::Build && field(MODE_FIELD) != Some(PLAN_TASK_MODE) =>
            {
                vec![format!("{TASK_TOOL_NAME}:{call_id}")]
            }
            _ => return,
        };
        self.edits = self.edits.saturating_add(1);
        self.targets.extend(targets);
    }
}

/// Any call to the todo tool, failed or empty ones included: the agent knows
/// the list is there.
fn touches_todos(name: &str, input: &Value, aliases: Option<&ToolNameAliases>) -> bool {
    match name {
        TODOWRITE_TOOL_NAME => true,
        BATCH_TOOL_NAME => batch::child_calls(input)
            .iter()
            .any(|(child, params)| touches_todos(canonical(aliases, child), params, aliases)),
        _ => false,
    }
}

/// A batch child keeps the name the model wrote, which under a provider that
/// renames tools is the wire name rather than the registry's.
fn canonical<'a>(aliases: Option<&'a ToolNameAliases>, name: &'a str) -> &'a str {
    aliases
        .and_then(|aliases| aliases.get(name))
        .map_or(name, String::as_str)
}

fn render(progress: &Progress) -> Message {
    Message::synthetic(
        TODO_NUDGE_PROMPT
            .replace(ROUNDS_SLOT, &progress.rounds.to_string())
            .replace(EDITS_SLOT, &progress.edits.to_string()),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use caudra_providers::{ContentBlock, Role};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::tools::FILE_READ_TOOL_NAME;

    const REQUEST: &str = "add the flag, document it, and test it";
    const DONE: &str = "ok";
    const FAILURE: &str = "old_string not found";
    const FIRST: &str = "src/a.rs";
    const SECOND: &str = "src/b.rs";
    const THIRD: &str = "docs/flag.md";
    const WIRE_TODO: &str = "TodoWrite";
    const HEADING: &str = "# Track multi-step work";
    const UNFILLED_SLOT: &str = "every slot must be filled";
    const NOT_SYNTHETIC: &str = "the reminder must read as Caudra's, not the user's";
    const AUTOPILOT_SEQ: u32 = 1;
    const ROUNDS: u32 = 8;
    const EDITS: u32 = 3;

    #[derive(Clone)]
    enum Step {
        Request,
        Synthetic(String),
        Autopilot(AutopilotMessageKind),
        /// One response with these calls, each answered with its outcome.
        Calls(Vec<(&'static str, Value, Outcome)>),
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Done,
        Failed,
        Batch(usize),
        Quoting,
    }

    use Outcome::{Batch, Done, Failed, Quoting};
    use Step::{Autopilot, Calls, Request, Synthetic};

    fn messages(steps: Vec<Step>) -> Vec<Message> {
        messages_from(steps, 0)
    }

    /// Call ids count steps from `first`, so two lists joined never share one.
    fn messages_from(steps: Vec<Step>, first: usize) -> Vec<Message> {
        steps
            .into_iter()
            .zip(first..)
            .flat_map(|(step, index)| match step {
                Request => vec![Message::user(REQUEST.into())],
                Synthetic(text) => vec![Message::synthetic(text)],
                Autopilot(kind) => vec![Message::autopilot_observation(
                    REQUEST.into(),
                    AutopilotOrigin {
                        seq: AUTOPILOT_SEQ,
                        kind,
                    },
                )],
                Calls(calls) => {
                    let ids: Vec<String> = (0..calls.len())
                        .map(|call| format!("call_{index}_{call}"))
                        .collect();
                    vec![
                        Message {
                            role: Role::Assistant,
                            content: calls
                                .iter()
                                .zip(&ids)
                                .map(|((name, input, _), id)| {
                                    ContentBlock::tool_use(id, *name, input.clone())
                                })
                                .collect(),
                            ..Default::default()
                        },
                        Message {
                            role: Role::User,
                            content: calls
                                .iter()
                                .zip(ids)
                                .map(|((.., outcome), id)| ContentBlock::ToolResult {
                                    tool_use_id: id,
                                    content: match outcome {
                                        Done => DONE.into(),
                                        Failed => FAILURE.into(),
                                        Batch(children) => {
                                            format!("All {children} tools executed successfully.")
                                        }
                                        Quoting => format!("{TODO_NUDGE_OPEN}{DONE}"),
                                    },
                                    is_error: matches!(outcome, Failed),
                                    output_ref: None,
                                })
                                .collect(),
                            ..Default::default()
                        },
                    ]
                }
            })
            .collect()
    }

    fn edit(path: &str) -> Step {
        Calls(vec![(
            FILE_EDIT_TOOL_NAME,
            json!({ "filePath": path }),
            Done,
        )])
    }

    fn read() -> Step {
        Calls(vec![(
            FILE_READ_TOOL_NAME,
            json!({ "filePath": FIRST }),
            Done,
        )])
    }

    fn todos(items: Value) -> Step {
        Calls(vec![(TODOWRITE_TOOL_NAME, json!({ "todos": items }), Done)])
    }

    fn batch_of(calls: &[(&str, &str)]) -> Value {
        json!({ "tool_calls": calls.iter().map(|(tool, path)| json!({ "tool": tool, "parameters": { "filePath": path } })).collect::<Vec<_>>() })
    }

    fn three_edits() -> Vec<Step> {
        vec![Request, edit(FIRST), edit(SECOND), edit(THIRD)]
    }

    fn reads(count: usize) -> Vec<Step> {
        std::iter::once(Request)
            .chain(std::iter::repeat_with(read).take(count))
            .collect()
    }

    fn gates() -> Gates {
        Gates {
            edits: EDITS,
            rounds: ROUNDS,
            warranted: false,
        }
    }

    fn fires(steps: Vec<Step>) -> bool {
        reminder(
            &History::new(messages(steps)),
            &AgentMode::Build,
            None,
            &gates(),
        )
        .is_some()
    }

    #[test_case(three_edits() => true ; "edits_across_files_fire")]
    #[test_case(vec![Request, edit(FIRST), edit(SECOND)] => false ; "below_the_edit_count")]
    #[test_case(vec![Request, edit(FIRST), edit(FIRST), edit(FIRST)] => false ; "edits_to_one_file_stay_quiet")]
    #[test_case(vec![Request, edit(FIRST), edit(SECOND), Calls(vec![(FILE_EDIT_TOOL_NAME, json!({ "filePath": THIRD }), Failed)])] => false ; "a_failed_edit_does_not_count")]
    #[test_case(reads(8) => true ; "rounds_of_reads_fire")]
    #[test_case(reads(7) => false ; "below_the_round_count")]
    #[test_case(vec![Request, Calls(vec![(FILE_EDIT_TOOL_NAME, json!({ "filePath": FIRST }), Done), (FILE_EDIT_TOOL_NAME, json!({ "filePath": SECOND }), Done), (FILE_EDIT_TOOL_NAME, json!({ "filePath": THIRD }), Done)])] => true ; "parallel_edits_count_each")]
    #[test_case(vec![Request, Calls(vec![(BATCH_TOOL_NAME, batch_of(&[(FILE_EDIT_TOOL_NAME, FIRST), (FILE_WRITE_TOOL_NAME, SECOND), (FILE_EDIT_TOOL_NAME, THIRD)]), Batch(3))])] => true ; "a_successful_batch_counts_its_edits")]
    #[test_case(vec![Request, Calls(vec![(BATCH_TOOL_NAME, batch_of(&[(FILE_EDIT_TOOL_NAME, FIRST), (FILE_WRITE_TOOL_NAME, SECOND), (FILE_EDIT_TOOL_NAME, THIRD)]), Done)])] => false ; "a_batch_without_a_clean_tally_counts_nothing")]
    #[test_case(vec![Request, Calls(vec![(TASK_TOOL_NAME, json!({ "prompt": REQUEST }), Done)]), Calls(vec![(TASK_TOOL_NAME, json!({ "prompt": REQUEST }), Done)]), edit(FIRST)] => true ; "delegations_count_as_changes")]
    #[test_case(vec![Request, Calls(vec![(TASK_TOOL_NAME, json!({ "prompt": REQUEST, "mode": "plan" }), Done)]), edit(FIRST), edit(SECOND)] => false ; "a_planning_task_is_not_a_change")]
    #[test_case(vec![Request, Calls(vec![(FILE_APPLY_PATCH_TOOL_NAME, json!({ "patchText": "*** Begin Patch\n*** Update File: src/a.rs\n*** Update File: src/b.rs\n*** End Patch" }), Done)]), edit(FIRST), edit(SECOND)] => true ; "a_patch_names_its_files")]
    #[test_case(vec![Request, edit(FIRST), todos(json!([])), edit(SECOND), edit(THIRD)] => false ; "an_empty_list_suppresses")]
    #[test_case(vec![Request, edit(FIRST), Calls(vec![(TODOWRITE_TOOL_NAME, json!({}), Failed)]), edit(SECOND), edit(THIRD)] => false ; "a_failed_todo_call_suppresses")]
    #[test_case(vec![Request, Calls(vec![(BATCH_TOOL_NAME, json!({ "tool_calls": [{ "tool": TODOWRITE_TOOL_NAME, "parameters": {} }] }), Done)]), edit(FIRST), edit(SECOND), edit(THIRD)] => false ; "a_batched_todo_call_suppresses")]
    #[test_case(vec![todos(json!([])), Request, edit(FIRST), edit(SECOND), edit(THIRD)] => true ; "a_todo_call_before_the_request_does_not_suppress")]
    #[test_case(vec![Request, edit(FIRST), edit(SECOND), edit(THIRD), Synthetic(TODO_NUDGE_PROMPT.into()), edit(FIRST)] => false ; "an_earlier_reminder_suppresses")]
    #[test_case(vec![Request, edit(FIRST), edit(SECOND), edit(THIRD), Synthetic(TODO_NUDGE_PROMPT.into()), Request, edit(FIRST), edit(SECOND), edit(THIRD)] => true ; "a_new_request_rearms")]
    #[test_case(vec![Request, edit(FIRST), edit(SECOND), Calls(vec![(FILE_READ_TOOL_NAME, json!({}), Quoting)]), edit(THIRD)] => true ; "a_quoted_reminder_is_not_a_reminder")]
    #[test_case(vec![Request, edit(FIRST), edit(SECOND), edit(THIRD), Autopilot(AutopilotMessageKind::Implement)] => false ; "an_autopilot_go_ahead_resets_the_count")]
    #[test_case(vec![Request, edit(FIRST), edit(SECOND), Autopilot(AutopilotMessageKind::Reply), edit(THIRD)] => true ; "an_autopilot_reply_is_not_a_request")]
    #[test_case(vec![edit(FIRST), edit(SECOND), edit(THIRD)] => false ; "nothing_without_a_request")]
    fn the_reminder_follows_the_work_since_the_request(steps: Vec<Step>) -> bool {
        fires(steps)
    }

    #[test_case(None => true ; "an_unknown_wire_name_is_not_the_todo_tool")]
    #[test_case(Some(TODOWRITE_TOOL_NAME) => false ; "a_wire_name_resolves_to_the_todo_tool")]
    fn todo_calls_resolve_wire_names(canonical: Option<&str>) -> bool {
        let aliases: Option<ToolNameAliases> = canonical
            .map(|canonical| Arc::new(HashMap::from([(WIRE_TODO.into(), canonical.into())])));
        let mut steps = three_edits();
        steps.insert(1, Calls(vec![(WIRE_TODO, json!({ "todos": [] }), Done)]));
        let history = History::new(messages(steps));
        reminder(&history, &AgentMode::Build, aliases.as_ref(), &gates()).is_some()
    }

    #[test_case(0, 0, false, three_edits() => false ; "both_counts_off")]
    #[test_case(0, ROUNDS, false, three_edits() => false ; "edit_count_off")]
    #[test_case(EDITS, 0, false, reads(10) => false ; "round_count_off")]
    #[test_case(1, 0, false, vec![Request, edit(FIRST)] => true ; "a_count_of_one_needs_one_file")]
    #[test_case(EDITS, ROUNDS, true, vec![Request, edit(FIRST)] => true ; "advice_lowers_the_edit_count")]
    #[test_case(EDITS, ROUNDS, true, reads(2) => false ; "advice_still_needs_a_change")]
    #[test_case(0, ROUNDS, true, vec![Request, edit(FIRST)] => false ; "advice_never_turns_the_edit_count_on")]
    fn the_gates_follow_the_settings(
        edits: u32,
        rounds: u32,
        warranted: bool,
        steps: Vec<Step>,
    ) -> bool {
        let gates = Gates {
            edits,
            rounds,
            warranted,
        };
        reminder(
            &History::new(messages(steps)),
            &AgentMode::Build,
            None,
            &gates,
        )
        .is_some()
    }

    #[test_case(true, vec![Request, edit(FIRST)] => true ; "only_advice_let_it_in")]
    #[test_case(true, three_edits() => false ; "the_counts_reached_anyway")]
    fn advice_is_credited_only_when_it_decided(warranted: bool, steps: Vec<Step>) -> bool {
        let gates = Gates {
            warranted,
            ..gates()
        };
        reminder(
            &History::new(messages(steps)),
            &AgentMode::Build,
            None,
            &gates,
        )
        .expect("the reminder goes in")
        .advised
    }

    #[test]
    fn a_build_task_is_no_change_while_planning() {
        let task = || Calls(vec![(TASK_TOOL_NAME, json!({ "prompt": REQUEST }), Done)]);
        let history = History::new(messages(vec![Request, task(), task(), task()]));
        let mode = AgentMode::Plan(std::path::PathBuf::from(THIRD));
        assert!(reminder(&history, &mode, None, &gates()).is_none());
    }

    #[test_case(vec![Request, edit(FIRST)], vec![edit(SECOND), edit(THIRD)] => true ; "changes_before_the_seam_still_count")]
    #[test_case(vec![Request, edit(FIRST), todos(json!([]))], vec![edit(SECOND), edit(THIRD)] => false ; "a_todo_call_before_the_seam_still_counts")]
    fn the_count_reads_across_compaction_seams(archived: Vec<Step>, active: Vec<Step>) -> bool {
        let archived_steps = archived.len();
        let mut history = History::new(messages(archived));
        let superseded = history.item_at_message_boundary(history.len());
        history.replace_superseding(messages_from(active, archived_steps), superseded);
        reminder(&history, &AgentMode::Build, None, &gates()).is_some()
    }

    #[test]
    fn the_reminder_reports_the_work_so_far() {
        let mut steps = three_edits();
        steps.push(read());
        let nudge = reminder(
            &History::new(messages(steps)),
            &AgentMode::Build,
            None,
            &gates(),
        )
        .expect("three edits across files call for a list");
        let text = nudge.message.first_text_content().unwrap();
        assert!(text.starts_with(TODO_NUDGE_OPEN));
        assert!(text.contains(HEADING));
        assert!(
            text.contains("made 4 rounds of tool calls, 3 of them"),
            "{UNFILLED_SLOT}"
        );
        assert!(
            !text.contains(EDITS_SLOT) && !text.contains(ROUNDS_SLOT),
            "{UNFILLED_SLOT}"
        );
        assert_eq!(
            nudge.message.display_text.as_deref(),
            Some(""),
            "{NOT_SYNTHETIC}"
        );
        assert!(!nudge.advised);
    }
}
