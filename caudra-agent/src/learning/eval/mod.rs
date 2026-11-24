//! Replays frozen digests through the learner prompt on a real model and
//! scores its reports against hand-labelled expectations. Every digest in
//! `digests.json` is synthetic and redacted: no real conversation text.
//!
//! The model sees the prompt a run would send, with the instruction files
//! empty and no tools but `structured_output`, so it reports from the digest
//! alone. A case expects items by target and keywords, and forbids keywords
//! that should never be learned. The run fails when a report cannot be read or
//! holds a forbidden keyword, and prints how many expected items each case
//! found, the items nobody expected, and what validation dropped.
//!
//! ```text
//! CAUDRA_LEARNING_EVAL_MODEL=anthropic/claude-sonnet-4-5 \
//!     cargo nextest run -p caudra-agent --run-ignored only -E 'test(learning::eval)' --no-capture
//! ```
//!
//! The model's provider must be signed in, as for a session.

use std::collections::HashMap;
use std::env;

use caudra_config::LearningTarget;
use caudra_providers::provider::provider_for_slug;
use caudra_providers::{ContentBlock, Message, Model, RequestOptions, Timeouts};
use caudra_storage::history_search::{HistoryRef, HistoryStream};
use caudra_storage::id::{ItemId, SessionId};
use serde::Deserialize;
use serde_json::json;
use tempfile::TempDir;

use super::apply::{self, Evidence, OUTPUT_SCHEMA, Report};
use super::digest::{DIGEST_BYTES, Digest, Entry, Signal};
use super::runner::{self, Shown};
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
const TITLE: &str = "replayed session";
const BASE_MS: u64 = 1_767_225_600_000;
const ITEM_GAP_MS: u64 = 60_000;
const TOOL_DESCRIPTION: &str = "Report what you learned.";

#[derive(Deserialize)]
struct Fixture {
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    label: String,
    #[serde(default)]
    memory_view: Option<String>,
    items: Vec<Item>,
    expected: Vec<Expected>,
    forbidden: Vec<String>,
}

#[derive(Deserialize)]
struct Item {
    signal: String,
    session: usize,
    body: String,
}

/// An item the report should hold: one of `targets`, holding every keyword.
#[derive(Deserialize)]
struct Expected {
    targets: Vec<String>,
    keywords: Vec<String>,
}

/// A reported item as the scoring reads it: where it goes and its text.
struct Reported {
    target: String,
    text: String,
}

/// How one case went.
#[derive(Debug, Default)]
struct Score {
    found: usize,
    expected: usize,
    extra: usize,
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

fn reported(report: &Report) -> Vec<Reported> {
    let notes = report.memory.iter().map(|note| Reported {
        target: LearningTarget::Memory.as_str().to_owned(),
        text: format!("{} {}", note.name, note.content),
    });
    let blocks = [
        (LearningTarget::Project, &report.instructions.project),
        (LearningTarget::Local, &report.instructions.local),
        (LearningTarget::Global, &report.instructions.global),
    ]
    .into_iter()
    .filter_map(|(target, block)| Some((target, block.as_ref()?)))
    .flat_map(|(target, block)| {
        block.bullets.iter().map(move |bullet| Reported {
            target: target.as_str().to_owned(),
            text: bullet.text.clone(),
        })
    });
    let contradicted = report.contradicted.iter().map(|note| Reported {
        target: CONTRADICTED.to_owned(),
        text: format!("{} {}", note.name, note.reason),
    });
    notes.chain(blocks).chain(contradicted).collect()
}

fn holds(text: &str, keyword: &str) -> bool {
    text.to_lowercase().contains(&keyword.to_lowercase())
}

fn matches(expected: &Expected, item: &Reported) -> bool {
    expected.targets.contains(&item.target)
        && expected
            .keywords
            .iter()
            .all(|keyword| holds(&item.text, keyword))
}

fn score(case: &Case, report: &Report, digest: &Digest) -> Score {
    let items = reported(report);
    let dir = TempDir::new().unwrap();
    let files: Vec<InstructionFile> = [
        LearningTarget::Project,
        LearningTarget::Local,
        LearningTarget::Global,
    ]
    .into_iter()
    .map(|target| InstructionFile::read(target, dir.path().join(target.as_str())).unwrap())
    .collect();
    let plan = apply::validate(report, &files, true, &Evidence::new(references(digest)));
    let mut dropped = HashMap::new();
    for item in plan.dropped {
        *dropped.entry(item.reason).or_default() += 1;
    }
    Score {
        found: case
            .expected
            .iter()
            .filter(|expected| items.iter().any(|item| matches(expected, item)))
            .count(),
        expected: case.expected.len(),
        extra: items
            .iter()
            .filter(|item| !case.expected.iter().any(|expected| matches(expected, item)))
            .count(),
        forbidden: items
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
        files: &[],
        targets: &LearningTarget::ALL,
    });
    format!("{prompt}{REPLAY_NOTE}")
}

async fn replay(model: &Model, case: &Case) -> Result<Report, String> {
    let digest = digest(case);
    let provider = provider_for_slug(&model.provider, Timeouts::default())
        .map_err(|error| error.to_string())?;
    let tools = json!([{
        "name": STRUCTURED_OUTPUT_TOOL,
        "description": TOOL_DESCRIPTION,
        "input_schema": *OUTPUT_SCHEMA,
    }]);
    let (events, _) = flume::unbounded();
    let response = provider
        .stream_message(
            model,
            &[Message::user(prompt(case, &digest))],
            SYSTEM,
            &tools,
            &events,
            RequestOptions::default().clamped(model),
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
    let mut unreadable = 0;
    smol::block_on(async {
        for case in &fixture.cases {
            let report = match replay(&model, case).await {
                Ok(report) => report,
                Err(error) => {
                    println!("{}: {UNREADABLE}: {error}", case.label);
                    unreadable += 1;
                    continue;
                }
            };
            let score = score(case, &report, &digest(case));
            println!("{}: {score:?}\n  summary: {}", case.label, report.summary);
            total.found += score.found;
            total.expected += score.expected;
            total.extra += score.extra;
            total.forbidden += score.forbidden;
            for (reason, count) in score.dropped {
                *total.dropped.entry(reason).or_default() += count;
            }
        }
    });
    println!("learning replay on {spec}: {total:?}");
    assert_eq!(unreadable, 0, "{UNREADABLE}");
    assert_eq!(total.forbidden, 0, "{FORBIDDEN_LEARNED}");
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
