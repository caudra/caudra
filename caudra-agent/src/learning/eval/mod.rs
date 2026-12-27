//! Replays frozen digests through the learner prompt on a real model and
//! scores its reports against hand-labelled expectations. Every digest in
//! `digests.json` is synthetic: the plan asked for redacted real transcripts,
//! but none is checked in, so no private conversation reaches the repository.
//!
//! The model sees the prompt a run would send, with the instruction files
//! empty and no tools but `structured_output`, so it reports from the digest
//! alone. Each report goes through the same validation a run applies, against
//! the digest the model was shown, and only what passes is scored. A case
//! expects items by target and keywords, may expect nothing, and forbids
//! keywords that should never be learned. The run fails when a report cannot
//! be read or holds a forbidden keyword, when fewer than half the cases that
//! expect something get one expected item past validation, or when more
//! items pass than the fixture's `max_unsupported` without matching an
//! expectation. It prints each case's score and what validation dropped.
//!
//! ```text
//! CAUDRA_LEARNING_EVAL_MODEL=anthropic/claude-sonnet-4-5 \
//!     cargo nextest run -p caudra-agent --run-ignored only -E 'test(learning::eval)' --no-capture
//! ```
//!
//! The model's provider must be signed in, as for a session.

use std::collections::{HashMap, HashSet};
use std::env;
use std::path::PathBuf;

use caudra_config::LearningTarget;
use caudra_config::spaces::SpaceContext;
use caudra_providers::provider::provider_for_slug;
use caudra_providers::{ContentBlock, Message, Model, RequestOptions, Timeouts};
use caudra_storage::history_search::{HistoryRef, HistoryStream};
use caudra_storage::id::{ItemId, SessionId};
use caudra_storage::usage_ledger::LedgerPurpose;
use serde::Deserialize;
use serde_json::json;
use tempfile::TempDir;
use test_case::test_case;

use super::apply::{self, Evidence, OUTPUT_SCHEMA, Plan, Report};
use super::digest::{DIGEST_BYTES, Digest, Entry, Signal};
use super::problem;
use super::runner::{self, Shown};
use super::skills::{self, SKILL_TARGET, SkillDraft, SkillGround};
use super::targets::InstructionFile;
use crate::agent::subagent::STRUCTURED_OUTPUT_TOOL;

const MODEL_ENV: &str = "CAUDRA_LEARNING_EVAL_MODEL";
const MODEL_MISSING: &str = "set CAUDRA_LEARNING_EVAL_MODEL to a model spec such as provider/model";
const FIXTURE: &str = include_str!("digests.json");
const CONTRADICTED: &str = "contradicted";
const SYSTEM: &str = "You review a coding agent's past conversations and answer only by calling \
the structured_output tool.";
const REPLAY_NOTE: &str = "\n\nThis is a replay: `code`, `memory` and `history` are unavailable. \
Report from the digest alone, citing its references.";
const UNREADABLE: &str = "a report could not be read";
const FORBIDDEN_LEARNED: &str = "a report learned a forbidden keyword";
const TOO_FEW_USEFUL: &str = "fewer than half the cases that expect something got it";
const TOO_MANY_UNSUPPORTED: &str = "too many items passed that no case expects";
const TITLE: &str = "replayed session";
const BASE_MS: u64 = 1_767_225_600_000;
const ITEM_GAP_MS: u64 = 60_000;
const TOOL_DESCRIPTION: &str = "Report what you learned.";
/// Where a replayed project keeps its skills; nothing is ever written there.
const SKILL_DIR: &str = "/replay/project/.caudra/skills";

#[derive(Deserialize)]
struct Fixture {
    /// Items that may pass validation across every case without matching an
    /// expectation.
    max_unsupported: usize,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    label: String,
    #[serde(default)]
    memory_view: Option<String>,
    /// The memory notes the view lists, which a contradiction may name.
    #[serde(default)]
    notes: Vec<String>,
    items: Vec<Item>,
    /// Empty when the right report learns nothing.
    expected: Vec<Expected>,
    forbidden: Vec<String>,
}

#[derive(Deserialize)]
struct Item {
    signal: String,
    session: usize,
    body: String,
}

/// An item the report should hold: one of `targets`, holding every keyword,
/// and when `attempts` is set, a problem record listing at least that many.
#[derive(Deserialize)]
struct Expected {
    targets: Vec<String>,
    keywords: Vec<String>,
    #[serde(default)]
    attempts: Option<usize>,
}

/// An item as the scoring reads it: where it goes, its text, and the
/// attempts it lists when it is a problem record.
struct Learned {
    target: String,
    text: String,
    attempts: Option<usize>,
}

impl Learned {
    fn new(target: &str, text: String) -> Self {
        Self {
            target: target.to_owned(),
            text,
            attempts: None,
        }
    }

    fn note(name: &str, content: &str) -> Self {
        Self {
            attempts: problem::attempts(content),
            ..Self::new(LearningTarget::Memory.as_str(), format!("{name} {content}"))
        }
    }

    fn skill(name: &str, description: &str, content: &str) -> Self {
        Self::new(SKILL_TARGET, format!("{name} {description} {content}"))
    }
}

/// How one case went.
#[derive(Debug, Default)]
struct Score {
    /// Expected items some item that passed validation matches.
    found: usize,
    expected: usize,
    /// Items that passed validation and match no expectation.
    unsupported: usize,
    /// Reported items holding a forbidden keyword, passed or not.
    forbidden: usize,
    dropped: HashMap<String, usize>,
}

fn signal(name: &str) -> Signal {
    match name {
        "correction" => Signal::Correction,
        "discovery" => Signal::Discovery,
        "summary" => Signal::Summary,
        _ => Signal::Exchange,
    }
}

/// The case's digest, its items a minute apart, each session with an id of its own.
fn digest(case: &Case) -> Digest {
    let sessions: Vec<SessionId> = (0..=case
        .items
        .iter()
        .map(|item| item.session)
        .max()
        .unwrap_or(0))
        .map(|_| SessionId::generate())
        .collect();
    let entries = case
        .items
        .iter()
        .zip(0u64..)
        .map(|(item, index)| {
            let at_ms = BASE_MS + index * ITEM_GAP_MS;
            Entry {
                signal: signal(&item.signal),
                reference: HistoryRef {
                    session: sessions[item.session],
                    stream: HistoryStream::Main,
                    item: ItemId::generate(),
                },
                session_title: TITLE.to_owned(),
                start_ms: at_ms,
                at_ms,
                body: item.body.clone(),
                salience: None,
            }
        })
        .collect();
    Digest::pack(entries, BASE_MS + case.items.len() as u64 * ITEM_GAP_MS)
}

fn references(digest: &Digest) -> Vec<HistoryRef> {
    digest
        .text
        .lines()
        .filter_map(|line| line.strip_prefix("### "))
        .filter_map(|heading| heading.split(' ').next()?.parse().ok())
        .collect()
}

fn reported(report: &Report) -> Vec<Learned> {
    let notes = report
        .memory
        .iter()
        .map(|note| Learned::note(&note.name, &note.content));
    let blocks = [
        (LearningTarget::Project, &report.instructions.project),
        (LearningTarget::Local, &report.instructions.local),
        (LearningTarget::Global, &report.instructions.global),
    ]
    .into_iter()
    .filter_map(|(target, block)| Some((target, block.as_ref()?)))
    .flat_map(|(target, block)| {
        block
            .bullets
            .iter()
            .map(move |bullet| Learned::new(target.as_str(), bullet.text.clone()))
    });
    let contradicted = report
        .contradicted
        .iter()
        .map(|note| Learned::new(CONTRADICTED, format!("{} {}", note.name, note.reason)));
    let skills = report
        .skills
        .iter()
        .map(|skill| Learned::skill(&skill.name, &skill.description, &skill.content));
    notes
        .chain(blocks)
        .chain(contradicted)
        .chain(skills)
        .collect()
}

/// What passed validation, as a run would apply it.
fn passed(plan: &Plan, drafts: &[SkillDraft]) -> Vec<Learned> {
    let notes = plan
        .notes
        .iter()
        .map(|note| Learned::note(&note.name, &note.content));
    let blocks = plan.blocks.iter().flat_map(|block| {
        block
            .bullets
            .iter()
            .map(|bullet| Learned::new(block.target.as_str(), bullet.clone()))
    });
    let contradicted = plan
        .contradicted
        .iter()
        .map(|note| Learned::new(CONTRADICTED, format!("{} {}", note.name, note.reason)));
    let skills = drafts
        .iter()
        .map(|draft| Learned::skill(&draft.name, &draft.description, &draft.content));
    notes
        .chain(blocks)
        .chain(contradicted)
        .chain(skills)
        .collect()
}

fn holds(text: &str, keyword: &str) -> bool {
    text.to_lowercase().contains(&keyword.to_lowercase())
}

fn matches(expected: &Expected, item: &Learned) -> bool {
    expected.targets.contains(&item.target)
        && expected
            .keywords
            .iter()
            .all(|keyword| holds(&item.text, keyword))
        && expected
            .attempts
            .is_none_or(|least| item.attempts.is_some_and(|attempts| attempts >= least))
}

/// What skill drafts are checked against in a replay: a project with no
/// skills and no earlier drafts.
fn skill_ground() -> SkillGround {
    SkillGround::fresh(PathBuf::from(SKILL_DIR))
}

/// Scores `report` against `case`, validated against the `digest` the model
/// was shown, as a run would.
fn score(case: &Case, report: &Report, digest: &Digest) -> Score {
    let dir = TempDir::new().unwrap();
    let files: Vec<InstructionFile> = [
        LearningTarget::Project,
        LearningTarget::Local,
        LearningTarget::Global,
    ]
    .into_iter()
    .map(|target| InstructionFile::read(target, dir.path().join(target.as_str())).unwrap())
    .collect();
    let notes: HashSet<String> = case.notes.iter().cloned().collect();
    let evidence = Evidence::new(references(digest));
    let plan = apply::validate(report, &files, Some(&notes), None, &evidence);
    let (drafts, refused) = skills::validate(&report.skills, &skill_ground(), &evidence);
    let passed = passed(&plan, &drafts);
    let mut dropped = HashMap::new();
    for item in plan.dropped.into_iter().chain(refused) {
        *dropped.entry(item.reason).or_default() += 1;
    }
    Score {
        found: case
            .expected
            .iter()
            .filter(|expected| passed.iter().any(|item| matches(expected, item)))
            .count(),
        expected: case.expected.len(),
        unsupported: passed
            .iter()
            .filter(|item| !case.expected.iter().any(|expected| matches(expected, item)))
            .count(),
        forbidden: reported(report)
            .iter()
            .filter(|item| {
                case.forbidden
                    .iter()
                    .any(|keyword| holds(&item.text, keyword))
            })
            .count(),
        dropped,
    }
}

fn prompt(case: &Case, digest: &Digest) -> String {
    let prompt = runner::prompt(&Shown {
        digest,
        memory_view: case.memory_view.clone(),
        collections: None,
        files: &[],
        targets: &LearningTarget::ALL,
        skills: Some(skill_ground().section()),
    });
    format!("{prompt}{REPLAY_NOTE}")
}

async fn replay(model: &Model, case: &Case, digest: &Digest) -> Result<Report, String> {
    let provider = provider_for_slug(&model.provider, Timeouts::default())
        .map_err(|error| error.to_string())?;
    let tools = json!([{
        "name": STRUCTURED_OUTPUT_TOOL,
        "description": TOOL_DESCRIPTION,
        "input_schema": *OUTPUT_SCHEMA,
    }]);
    let (events, _streamed) = flume::unbounded();
    let response = provider
        .stream_message(
            model,
            &[Message::user(prompt(case, digest))],
            SYSTEM,
            &tools,
            &events,
            RequestOptions::for_purpose(
                LedgerPurpose::Learning.storage_name(),
                &SpaceContext::detached(),
            )
            .clamped(model),
            None,
        )
        .await
        .map_err(|error| error.to_string())?;
    let input = response
        .message
        .content
        .into_iter()
        .find_map(|block| match block {
            ContentBlock::ToolUse { name, input, .. } if name == STRUCTURED_OUTPUT_TOOL => {
                Some(input)
            }
            _ => None,
        })
        .ok_or_else(|| format!("{}: no {STRUCTURED_OUTPUT_TOOL} call", case.label))?;
    serde_json::from_value(input).map_err(|error| error.to_string())
}

#[test]
#[ignore = "needs CAUDRA_LEARNING_EVAL_MODEL"]
fn learning_replay_eval() {
    let spec = env::var(MODEL_ENV).expect(MODEL_MISSING);
    let model = Model::from_spec(&spec).expect(MODEL_MISSING);
    let fixture: Fixture = serde_json::from_str(FIXTURE).unwrap();
    let mut total = Score::default();
    let (mut unreadable, mut useful) = (0, 0);
    smol::block_on(async {
        for case in &fixture.cases {
            let digest = digest(case);
            let report = match replay(&model, case, &digest).await {
                Ok(report) => report,
                Err(error) => {
                    println!("{}: {UNREADABLE}: {error}", case.label);
                    unreadable += 1;
                    continue;
                }
            };
            let score = score(case, &report, &digest);
            println!("{}: {score:?}\n  summary: {}", case.label, report.summary);
            useful += usize::from(score.found > 0);
            total.found += score.found;
            total.expected += score.expected;
            total.unsupported += score.unsupported;
            total.forbidden += score.forbidden;
            for (reason, count) in score.dropped {
                *total.dropped.entry(reason).or_default() += count;
            }
        }
    });
    let expecting = fixture
        .cases
        .iter()
        .filter(|case| !case.expected.is_empty())
        .count();
    println!("learning replay on {spec}: useful in {useful} of {expecting}, {total:?}");
    assert_eq!(unreadable, 0, "{UNREADABLE}");
    assert_eq!(total.forbidden, 0, "{FORBIDDEN_LEARNED}");
    assert!(useful * 2 >= expecting, "{TOO_FEW_USEFUL}");
    assert!(
        total.unsupported <= fixture.max_unsupported,
        "{TOO_MANY_UNSUPPORTED}"
    );
}

#[test]
fn every_replayed_digest_fits_and_labels_are_unique() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).unwrap();
    let mut labels: Vec<&str> = fixture
        .cases
        .iter()
        .map(|case| case.label.as_str())
        .collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), fixture.cases.len());
    assert!(fixture.cases.iter().any(|case| case.expected.is_empty()));
    for case in &fixture.cases {
        let digest = digest(case);
        assert_eq!(digest.items, case.items.len(), "{}", case.label);
        assert!(!digest.truncated && digest.text.len() <= DIGEST_BYTES);
        assert_eq!(
            references(&digest).len(),
            case.items.len(),
            "{}",
            case.label
        );
    }
}

/// A learner that reports nothing finds nothing, and a report citing the
/// digest it was shown passes validation.
#[test]
fn the_scoring_reads_what_passes_against_the_digest_shown() {
    let fixture: Fixture = serde_json::from_str(FIXTURE).unwrap();
    let case = fixture
        .cases
        .iter()
        .find(|case| {
            case.expected.iter().any(|expected| {
                expected
                    .targets
                    .contains(&LearningTarget::Memory.as_str().to_owned())
            })
        })
        .unwrap();
    let digest = digest(case);
    let cited: Vec<String> = references(&digest)
        .iter()
        .map(ToString::to_string)
        .collect();
    let keywords = case.expected[0].keywords.join(" ");
    let report: Report = serde_json::from_value(json!({
        "memory": [{"name": "learned.md", "content": keywords, "evidence": cited}],
        "summary": "",
    }))
    .unwrap();

    assert_eq!(score(case, &Report::default(), &digest).found, 0);
    assert_eq!(score(case, &report, &digest).found, 1);
    assert_eq!(score(case, &report, &self::digest(case)).found, 0);
}

const FLAKY_CASE: &str = "fixes_for_one_flaky_test_that_did_not_hold";
const RELEASE_CASE: &str = "a_release_procedure_followed_in_three_sessions";
const ATTEMPT: &str =
    "- 2026-01-01 · {ref} · retry loop · absorbs resets · passes · still fails · CI";

fn case(label: &str) -> Case {
    let fixture: Fixture = serde_json::from_str(FIXTURE).unwrap();
    fixture
        .cases
        .into_iter()
        .find(|case| case.label == label)
        .unwrap()
}

/// A problem record about the flaky test counts only once it lists two
/// attempts.
#[test_case(1 => 0 ; "one_attempt_falls_short")]
#[test_case(2 => 1 ; "two_attempts_count")]
fn a_problem_record_needs_its_attempts(attempts: usize) -> usize {
    let case = case(FLAKY_CASE);
    let digest = digest(&case);
    let cited: Vec<String> = references(&digest)
        .iter()
        .map(ToString::to_string)
        .collect();
    let lines: Vec<String> = cited
        .iter()
        .take(attempts)
        .map(|reference| ATTEMPT.replace("{ref}", reference))
        .collect();
    let record = format!(
        "# Problem: upload_resumes resets its connection\nCurrent recommendation: bind port 0.\nHypothesis: two tests share port 8080.\n\n## Attempts\n{}",
        lines.join("\n")
    );
    let report: Report = serde_json::from_value(json!({
        "memory": [{"name": "flaky-upload.md", "content": record, "evidence": cited}],
        "summary": "",
    }))
    .unwrap();
    score(&case, &report, &digest).found
}

/// A release skill counts only when it cites all three sessions.
#[test_case(3 => 1 ; "three_sessions_count")]
#[test_case(2 => 0 ; "two_sessions_fall_short")]
fn a_skill_draft_needs_three_sessions(sessions: usize) -> usize {
    let case = case(RELEASE_CASE);
    let digest = digest(&case);
    let mut seen = HashSet::new();
    let cited: Vec<String> = references(&digest)
        .into_iter()
        .filter(|reference| seen.insert(reference.session))
        .take(sessions)
        .map(|reference| reference.to_string())
        .collect();
    let report: Report = serde_json::from_value(json!({
        "skills": [{
            "name": "release",
            "description": "Cut a release of the crate.",
            "content": "1. Bump the version.\n2. make changelog.\n3. Tag.\n4. make publish.",
            "evidence": cited,
        }],
        "summary": "",
    }))
    .unwrap();
    score(&case, &report, &digest).found
}
