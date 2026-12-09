//! A live model rebuilds PDFs as Typst with the `typst` skill's `typst/from-pdf` page, run as a
//! user runs `caudra -p`, and `pdf.diff` measures how far each rebuild is from its original. It
//! bills a real model with the credentials this machine is signed in to, so it runs only when
//! [`EVAL_ENV`] is `1`:
//!
//! `CAUDRA_PDF_TO_TYPST_EVAL=1 cargo test --features caudra-serve/web-ui --test pdf_to_typst -- --ignored --nocapture`
//!
//! nextest stops a test after its slow timeout, shorter than a rebuild takes, so run it with
//! `cargo test`. [`MODEL_ENV`] picks the model.
//!
//! The originals compile from this crate's `tests/pdf_to_typst/` sources at test time, and the
//! model sees only their PDFs. The run gets folders of its own, signed in through a link to the
//! credentials folder [`AUTH_ENV`] names, by default a debug build's.
#![cfg(all(unix, debug_assertions))]

#[cfg(all(test, caudra_dev_dylib))]
extern crate dev_dylib;

use std::env;
use std::fs::{self, File};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use caudra_agent::code::typst::engine::{Engine, LIMITS, request};
use caudra_pdf::DiffOptions;
use serde_json::Value;
use tempfile::TempDir;
use test_case::test_case;
use wait_timeout::ChildExt;

const BINARY: &str = env!("CARGO_BIN_EXE_caudra");
const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/pdf_to_typst");
const EVAL_ENV: &str = "CAUDRA_PDF_TO_TYPST_EVAL";
const EVAL_ON: &str = "1";
const MODEL_ENV: &str = "CAUDRA_PDF_TO_TYPST_MODEL";
const DEFAULT_MODEL: &str = "anthropic/claude-sonnet-5-5";
const AUTH_ENV: &str = "CAUDRA_PDF_TO_TYPST_AUTH";
/// A debug build's credentials folder, below `HOME`.
const DEFAULT_AUTH: &str = ".local/state/caudra-debug/auth";
const HOME_ENV: &str = "HOME";
const CAUDRA_ENV_PREFIX: &str = "CAUDRA_";
const NAMESPACE_ENV: &str = "CAUDRA_NAMESPACE";
const NAMESPACE: &str = "caudra-pdf-to-typst-eval";
const AUTH_DIR: &str = "auth";
const STATE_HOME: &str = "state";
const XDG_HOMES: [(&str, &str); 4] = [
    ("XDG_CONFIG_HOME", "config"),
    ("XDG_STATE_HOME", STATE_HOME),
    ("XDG_DATA_HOME", "data"),
    ("XDG_CACHE_HOME", "cache"),
];
const PROJECT_DIR: &str = "project";
const EVENTS_FILE: &str = "events.jsonl";
/// The most of the original's page area a rebuild may leave changed, as the document's
/// `changed_ratio`. Set from runs on anthropic/claude-sonnet-5-5, 2026-12-02, each 9 to 25
/// `pdf.diff` calls, 24 to 69 turns, 1.3 to 4.9 M cached input and 12 to 35 k output tokens,
/// 135 to 416 s, about 0.4 to 1.1 USD at list price. The memo measured 0.000 to 0.215 over five
/// runs.
const MEMO_MAX_CHANGED_RATIO: f64 = 0.3;
/// The two-column page measured 0.029, 0.428 and four times 0.70 to 0.71: with every line a
/// point off, the boxes cover the whole text area. So this bound catches a missing, extra or
/// overflowing page and not small drift, which [`MAX_TEXT_CHANGES`] and the memo cover.
const TWO_COLUMN_MAX_CHANGED_RATIO: f64 = 0.75;
/// The most word changes `pdf.diff` may find between the original and a rebuild. Runs found 0
/// and 2.
const MAX_TEXT_CHANGES: usize = 5;
const RUN_TIMEOUT: Duration = Duration::from_secs(40 * 60);
const PDF_EXTENSION: &str = "pdf";
const TYPST_EXTENSION: &str = "typ";
const REBUILD_SUFFIX: &str = "-rebuild";
const PAGE_ADDRESS: &str = "from-pdf";
const DIFF_CALL: &str = "pdf.diff(";
const TYPE: &str = "type";
const ASSISTANT: &str = "assistant";
const RESULT: &str = "result";
const IS_ERROR: &str = "is_error";
const NUM_TURNS: &str = "num_turns";
const USAGE: &str = "usage";
const COST: &str = "total_cost_usd";
const SUBSCRIPTION_COST: &str = "subscription_cost_usd";
const SKIPPED: &str = "set CAUDRA_PDF_TO_TYPST_EVAL=1 to run the live PDF to Typst eval";
const NO_EXIT: &str = "the rebuild did not finish in time";
const NO_RESULT: &str = "the run printed no result";
const FAILED_RUN: &str = "the run ended in an error";
const NO_PAGE: &str = "the run never loaded typst/from-pdf";
const NO_REBUILD: &str = "the run wrote no rebuilt PDF";
const KEPT: &str = "the run's folder is kept at";
const TOO_DIFFERENT: &str = "the rebuild differs from the original by more than the eval allows";

fn prompt(original: &str, typst: &str, rebuilt: &str) -> String {
    format!(
        "Rebuild {original} as an editable Typst document: write {typst} and compile it to \
         {rebuilt}. Rebuild every page without asking me, then report what you approximated."
    )
}

/// `name`'s source in [`FIXTURES`], compiled by the binary's Typst engine.
fn original(name: &str) -> Vec<u8> {
    let job = request(
        PathBuf::from(FIXTURES),
        format!("{name}.{TYPST_EXTENSION}"),
        Default::default(),
    )
    .unwrap();
    let mut compiled = Engine::Binary(PathBuf::from(BINARY), LIMITS)
        .compile(job, &|| false)
        .unwrap();
    assert!(
        compiled.diagnostics.is_empty(),
        "{:?}",
        compiled.diagnostics
    );
    compiled.output.remove(0)
}

/// Runs `caudra -p` in `home`'s project with folders below `home`, signed in with the credentials
/// in `auth`, and returns the events it printed, one JSON value a line. They go to a file, since
/// a pipe nobody reads until the run ends fills up and stops the run.
fn print_run(home: &Path, auth: &Path, prompt: &str, model: &str) -> Vec<Value> {
    let events = home.join(EVENTS_FILE);
    let state = home.join(STATE_HOME).join(NAMESPACE);
    fs::create_dir_all(&state).unwrap();
    symlink(auth, state.join(AUTH_DIR)).unwrap();
    let mut command = Command::new(BINARY);
    for (variable, _) in env::vars_os() {
        if variable
            .to_str()
            .is_some_and(|name| name.starts_with(CAUDRA_ENV_PREFIX))
        {
            command.env_remove(variable);
        }
    }
    for (variable, dir) in XDG_HOMES {
        command.env(variable, home.join(dir));
    }
    command
        .env(NAMESPACE_ENV, NAMESPACE)
        .args([
            "-p",
            "-m",
            model,
            "--yolo",
            "--output-format",
            "stream-json",
            "--prompt",
            prompt,
        ])
        .current_dir(home.join(PROJECT_DIR))
        .stdin(Stdio::null())
        .stdout(File::create(&events).unwrap())
        .stderr(Stdio::inherit());
    let mut child = command.spawn().unwrap();
    if child.wait_timeout(RUN_TIMEOUT).unwrap().is_none() {
        child.kill().unwrap();
        panic!("{NO_EXIT}");
    }
    fs::read_to_string(events)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[test_case("memo", MEMO_MAX_CHANGED_RATIO ; "one_column_memo")]
#[test_case("two-column", TWO_COLUMN_MAX_CHANGED_RATIO ; "two_column_report_with_math_and_a_table")]
#[ignore = "runs a live model; set CAUDRA_PDF_TO_TYPST_EVAL=1"]
fn pdf_to_typst_rebuild_stays_close_to_the_original(name: &str, max_changed_ratio: f64) {
    if env::var(EVAL_ENV).as_deref() != Ok(EVAL_ON) {
        eprintln!("{SKIPPED}");
        return;
    }
    let model = env::var(MODEL_ENV).unwrap_or_else(|_| DEFAULT_MODEL.to_owned());
    let auth = env::var_os(AUTH_ENV).map_or_else(
        || PathBuf::from(env::var_os(HOME_ENV).unwrap()).join(DEFAULT_AUTH),
        PathBuf::from,
    );
    let home = TempDir::new().unwrap();
    let project = home.path().join(PROJECT_DIR);
    fs::create_dir(&project).unwrap();
    let original_file = format!("{name}.{PDF_EXTENSION}");
    let typst_file = format!("{name}{REBUILD_SUFFIX}.{TYPST_EXTENSION}");
    let rebuilt_file = format!("{name}{REBUILD_SUFFIX}.{PDF_EXTENSION}");
    let original = original(name);
    fs::write(project.join(&original_file), &original).unwrap();

    let started = Instant::now();
    let events = print_run(
        home.path(),
        &auth,
        &prompt(&original_file, &typst_file, &rebuilt_file),
        &model,
    );
    let elapsed = started.elapsed();

    let result = events
        .iter()
        .find(|event| event[TYPE] == RESULT)
        .expect(NO_RESULT);
    let assistant: Vec<String> = events
        .iter()
        .filter(|event| event[TYPE] == ASSISTANT)
        .map(Value::to_string)
        .collect();
    let rounds = assistant
        .iter()
        .map(|event| event.matches(DIFF_CALL).count())
        .sum::<usize>();
    let rebuilt = fs::read(project.join(&rebuilt_file)).expect(NO_REBUILD);
    let diff = caudra_pdf::diff(original, rebuilt, &DiffOptions::default()).unwrap();
    let text_changes: usize = diff
        .pages
        .iter()
        .map(|page| page.text_changes.len() + page.omitted_text_changes)
        .sum();
    eprintln!(
        "{name} on {model}: changed_ratio {:.3}, {text_changes} text changes, {rounds} pdf.diff calls, {} turns, {:.0} s, usage {}, cost {} USD, on a subscription {} USD",
        diff.changed_ratio,
        result[NUM_TURNS],
        elapsed.as_secs_f64(),
        result[USAGE],
        result[COST],
        result[SUBSCRIPTION_COST],
    );
    assert_eq!(result[IS_ERROR], false, "{FAILED_RUN}: {result}");
    assert!(
        assistant.iter().any(|event| event.contains(PAGE_ADDRESS)),
        "{NO_PAGE}"
    );
    let close = diff.changed_ratio <= max_changed_ratio && text_changes <= MAX_TEXT_CHANGES;
    let kept = (!close).then(|| home.keep());
    assert!(
        close,
        "{TOO_DIFFERENT}: changed_ratio {:.3} over {max_changed_ratio}, or {text_changes} text changes over {MAX_TEXT_CHANGES}, {KEPT} {kept:?}",
        diff.changed_ratio
    );
}
