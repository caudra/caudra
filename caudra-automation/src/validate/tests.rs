use serde_json::json;
use test_case::test_case;

use super::*;
use crate::engine::{ErrorKind, StopKind};
use crate::host::{ActionKind, FailureKind};
use crate::matcher::{TopicMatcher, first_match};
use crate::meta::MetaError;
use crate::replay::Answer;

const NOW_MS: i64 = 1_791_189_000_000;
const EVERY_TRIGGER: &str = r#"export const meta = {
    name: "every-trigger",
    description: "Declares one trigger of each kind",
    triggers: [
        { kind: "armed" },
        { kind: "idle", after: "2m" },
        { kind: "needs_input", inputs: ["plan", "messages"] },
        { kind: "goal_finished", verdicts: ["impossible"] },
        { kind: "message_received", audiences: ["direct", "topic"], topics: ["ci.failures"], senders: ["@ci-*"], consume: true },
        { kind: "work_finished", groups: ["swarm-tasks"], states: ["paused"] },
        { kind: "workflow_finished", workflows: ["review-changes"], statuses: ["failed"] },
        { kind: "schedule", every: "10m" },
    ],
    workflows: ["review-changes"],
};
log(event.trigger);
"#;
const ARGS_SCRIPT: &str = r#"export const meta = {
    name: "smoke-args",
    description: "Reads every kind of arg",
    triggers: [{ kind: "armed" }],
    args: {
        goals: { type: "list", min: 2 },
        file: { type: "string", example: "TODO.md" },
        mode: { type: "string", choices: ["fast", "careful"] },
        limit: { type: "int", min: 3, max: 9 },
        ratio: { type: "float", default_value: 0.5 },
        dry: { type: "bool" },
    },
};
state.args = args;
"#;
const READS_UNDECLARED: &str = r#"export const meta = { name: "typos", description: "Misspells its args", triggers: [{ kind: "armed" }], args: { goal: { type: "string", default_value: "Ship it" } } };
await message(args.goal + args.gaol);
"#;
const UNDECLARED_ARG: &str = "Property 'gaol' does not exist";
const SENDS_UNDECLARED: &str = r#"export const meta = { name: "chatty", description: "Sends without declaring it", triggers: [{ kind: "armed" }, { kind: "idle" }] };
if (event.trigger === "idle") { await send("@anyone", "hi"); }
"#;
const THROWS: &str = r#"export const meta = { name: "broken", description: "Fails on its smoke run", triggers: [{ kind: "armed" }] };
throw new Error("broken on purpose");
"#;
const LEFT_BY_AUTOPILOT: &str = r#"export const meta = { name: "left-to-me", description: "Logs what autopilot left to the user", triggers: [{ kind: "needs_input", inputs: ["autopilot"] }] };
log(event.input);
"#;
const MUST_VALIDATE: &str = "the script validates";
const MUST_COMMIT: &str = "the smoke run commits its args";

struct ExactTopics;

impl TopicMatcher for ExactTopics {
    fn matches(&self, pattern: &str, topic: &str) -> bool {
        pattern == topic
    }
}

fn validated(source: &str) -> Result<ValidationReport, ValidationError> {
    smol::block_on(validate(source, NOW_MS))
}

#[test]
fn done_is_recorded_without_effects_after_the_actions_before_it() {
    let source =
        format!("{EVERY_TRIGGER}\nawait log(event.session.title);\ndone(event.session.title);");
    let report = validated(&source).expect(MUST_VALIDATE);
    for smoke in report.smoke {
        assert_eq!(smoke.run.outcome.end, FiringEnd::Completed);
        let kinds: Vec<ActionKind> = smoke
            .run
            .actions
            .iter()
            .map(|action| action.request.kind())
            .collect();
        assert_eq!(kinds, [ActionKind::Log, ActionKind::Log, ActionKind::Done]);
        assert!(
            smoke
                .run
                .actions
                .iter()
                .all(|action| action.answer == Answer::Recorded)
        );
    }
}

#[test_case(r#"{ kind: "commission_finished" }"#; "every_commission")]
#[test_case(r#"{ kind: "commission_finished", assignees: ["@review-*"], states: ["deadline_exceeded"] }"#; "a_late_reviewer")]
fn a_commission_trigger_smoke_runs_on_an_event_it_matches(trigger: &str) {
    let source = format!(
        r#"export const meta = {{ name: "commissions", description: "Logs finished commissions", triggers: [{trigger}] }};
log(event.state + " " + (event.assignee ?? "") + " " + event.evidence.length);
"#
    );
    let report = validated(&source).expect(MUST_VALIDATE);
    let [smoke] = report.smoke.as_slice() else {
        panic!("{MUST_VALIDATE}: {report:?}");
    };
    assert_eq!(smoke.run.outcome.end, FiringEnd::Completed);
    let trigger = &report.meta.triggers[0];
    let event = canned_event(&report.meta, trigger, NOW_MS);
    assert_eq!(
        first_match(&report.meta.triggers, &event.detail, &ExactTopics),
        Some(0)
    );
}

#[test]
fn each_trigger_smoke_runs_on_an_event_its_options_match() {
    let report = validated(EVERY_TRIGGER).expect(MUST_VALIDATE);
    assert_eq!(
        report
            .smoke
            .iter()
            .map(|smoke| smoke.trigger)
            .collect::<Vec<_>>(),
        report
            .meta
            .triggers
            .iter()
            .map(Trigger::kind)
            .collect::<Vec<_>>()
    );
    for (index, trigger) in report.meta.triggers.iter().enumerate() {
        let event = canned_event(&report.meta, trigger, NOW_MS);
        let expected = (trigger.kind() != TriggerKind::Schedule).then_some(index);
        assert_eq!(
            first_match(&report.meta.triggers, &event.detail, &ExactTopics),
            expected,
            "{event:?}"
        );
    }
    assert!(report.smoke.iter().all(|smoke| {
        smoke.run.outcome.end == FiringEnd::Completed
            && smoke
                .run
                .actions
                .iter()
                .map(|action| action.request.kind())
                .eq([ActionKind::Log])
    }));
    assert_eq!(report.calls, ["log"]);
}

#[test]
fn smoke_args_take_defaults_examples_or_values_within_bounds() {
    let report = validated(ARGS_SCRIPT).expect(MUST_VALIDATE);
    let committed = report.smoke[0]
        .run
        .outcome
        .state
        .clone()
        .expect(MUST_COMMIT)
        .state;
    assert_eq!(
        committed,
        json!({ "args": {
            "goals": [SMOKE_STRING, SMOKE_STRING],
            "file": "TODO.md",
            "mode": "fast",
            "limit": 3,
            "ratio": 0.5,
            "dry": false,
        } })
    );
}

#[test]
fn an_autopilot_wait_smoke_runs_without_a_tool() {
    let report = validated(LEFT_BY_AUTOPILOT).expect(MUST_VALIDATE);

    assert_eq!(
        canned_event(&report.meta, &report.meta.triggers[0], NOW_MS).detail,
        EventDetail::NeedsInput {
            input: InputKind::Autopilot,
            tool: None,
            waiting_s: 0,
        }
    );
    assert_eq!(report.smoke[0].run.outcome.end, FiringEnd::Completed);
}

#[test]
fn undeclared_args_are_type_errors() {
    match validated(READS_UNDECLARED) {
        Err(ValidationError::Program(EngineError::Check(errors))) => {
            assert!(errors.contains(UNDECLARED_ARG), "{errors}");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn meta_errors_come_first() {
    assert_eq!(
        validated("const ready = true;"),
        Err(ValidationError::Program(EngineError::Meta(
            MetaError::NotFirst
        )))
    );
}

#[test_case(SENDS_UNDECLARED => (1, ErrorKind::Stop(StopKind::Capability)); "a_stop_on_the_second_trigger")]
#[test_case(THROWS => (0, ErrorKind::Failure(FailureKind::Script)); "a_script_error")]
fn a_smoke_run_that_does_not_complete_fails_validation(source: &str) -> (usize, ErrorKind) {
    match validated(source) {
        Err(ValidationError::Smoke { index, error }) => (index, error.kind),
        other => panic!("{other:?}"),
    }
}
