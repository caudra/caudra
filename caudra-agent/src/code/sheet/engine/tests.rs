use std::env;
#[cfg(target_os = "linux")]
use std::fs;
use std::io::{Cursor, Read, Write};
use std::process::{Command, ExitCode, Stdio, exit};
use std::time::Duration;

use serde_json::{Map, Value, json};
use test_case::test_case;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::*;
use crate::code::sheet::edit;
use crate::code::sheet::formula::{MAX_FORMULA_CHARS, MAX_FORMULA_NESTING};
use process::MEBIBYTE;

/// The environment variable that has [`the_engine_process`] run the engine.
const ENTRY_MARKER: &str = "CAUDRA_TEST_SHEET_ENGINE";
const ENTRY_TEST: &str = "the_engine_process";
const RUN: &str = "run";
/// Has [`the_engine_process`] end before it answers, as an engine that crashed.
const CRASH: &str = "crash";
const CRASHED: i32 = 3;
const SHEET: &str = "Q1";
const SHEET_PART: &str = "xl/worksheets/sheet1.xml";
const CHART_PART: &str = "xl/charts/chart1.xml";
const CHARTS: &str = "charts";
const PATH: &str = "budget.xlsx";
const HEADING: &str = "# Sheet changed";
const OTHER_BUILD: &str = "caudra/0.0.1 (linux; x86_64; 0000000)";
/// What IronCalc prints for a cell of a type it does not read.
const PRINTED: &[u8] = b"Invalid type (d) in Q1!A1";
const DATED_CELL: &str = "<c r=\"A1\" t=\"d\"><v>2024-01-31T00:00:00</v></c>";
/// A formula IronCalc computes by visiting every cell of a sheet but one column, one at a time.
pub(crate) const SLOW: &str = "=COUNTBLANK(B1:XFD1048576)";
pub(crate) const SHORT: Limits = Limits {
    time: Duration::from_secs(1),
    memory: LIMITS.memory,
};
pub(crate) const SMALL_MEBIBYTES: u64 = 256;
/// A memory cap a test reaches in a moment.
pub(crate) const SMALL: Limits = Limits {
    time: LIMITS.time,
    memory: SMALL_MEBIBYTES * MEBIBYTE,
};
/// The characters `REPT` starts a text that doubles each row with.
const REPEATED: usize = 30_000;
/// Rows of doubling text: the last holds far more than [`SMALL`] lets the engine hold.
const DOUBLINGS: usize = 15;
/// More than a pipe holds unless its reader enlarged it.
#[cfg(target_os = "linux")]
const PAST_A_PIPE: usize = 4 * 1024 * 1024;
/// The line of `/proc/<pid>/limits` that names a process's memory cap.
#[cfg(target_os = "linux")]
const DATA_LIMIT: &str = "Max data size";

/// The command that runs [`the_engine_process`] in this test binary as the engine.
pub(super) fn entry_command() -> Command {
    entry(RUN)
}

fn entry(marker: &str) -> Command {
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, module)| module);
    let mut command = process::command(env::current_exe().unwrap());
    command
        .args(["--exact", &format!("{module}::{ENTRY_TEST}"), "--nocapture"])
        .env(ENTRY_MARKER, marker);
    command
}

/// The engine's process when this test binary runs as one, and otherwise nothing. It ends the
/// process right after its answer, so libtest's own report never follows the frame.
#[test]
fn the_engine_process() {
    match env::var(ENTRY_MARKER).as_deref() {
        Ok(CRASH) => exit(CRASHED),
        Ok(_) => exit(i32::from(process::main() != ExitCode::SUCCESS)),
        Err(_) => {}
    }
}

fn created() -> Vec<u8> {
    Book::create(&[SHEET.to_owned()]).unwrap().save().unwrap()
}

fn set(cells: Value) -> CallJob {
    CallJob {
        act: Act::Edit(edit::set(cells.as_object().unwrap()).unwrap()),
        sheet: None,
        path: PATH.to_owned(),
        in_place: true,
    }
}

/// The cells of a `set` whose text doubles each row, from [`REPEATED`] characters in `Q1!A1`.
pub(crate) fn doubling() -> Value {
    let mut cells = Map::new();
    cells.insert(
        "Q1!A1".to_owned(),
        json!(format!("=REPT(\"x\",{REPEATED})")),
    );
    for row in 2..=DOUBLINGS {
        cells.insert(format!("Q1!A{row}"), json!(format!("=A{0}&A{0}", row - 1)));
    }
    Value::Object(cells)
}

/// `xlsx` with its first sheet holding [`SLOW`] in A1, as another program saved it.
pub(crate) fn slow(xlsx: &[u8]) -> Vec<u8> {
    let formula = SLOW.trim_start_matches('=');
    with_sheet(xlsx, &format!("<c r=\"A1\"><f>{formula}</f></c>"))
}

/// `xlsx` with its first sheet's part replaced by one holding `cells`, a row of `<c>` elements.
fn with_sheet(xlsx: &[u8], cells: &str) -> Vec<u8> {
    let markup = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData><row r=\"1\">{cells}</row></sheetData></worksheet>"
    );
    let mut source = ZipArchive::new(Cursor::new(xlsx)).unwrap();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..source.len() {
        let mut part = source.by_index(index).unwrap();
        let name = part.name().unwrap().into_owned();
        let mut contents = Vec::new();
        part.read_to_end(&mut contents).unwrap();
        let contents = match name == SHEET_PART {
            true => markup.as_bytes(),
            false => &contents,
        };
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(contents).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Everything the engine's process writes to standard output for a request stamped `stamp`.
fn output(stamp: &str, head: &[u8], workbooks: &[&[u8]]) -> Vec<u8> {
    let mut child = entry_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    frame::write_stamped(&mut child.stdin.take().unwrap(), stamp, head, workbooks).unwrap();
    child.wait_with_output().unwrap().stdout
}

fn answer_of(output: &[u8]) -> Result<Answer, SheetError> {
    let frame = frame::read(&mut Cursor::new(output)).unwrap();
    serde_json::from_slice(&frame.head).unwrap()
}

#[test]
fn every_job_runs_in_the_engine_process() {
    let engine = Engine::Entry(LIMITS);
    let created = created();
    let (called, saved) = engine
        .call(set(json!({"Q1!A1": 2, "Q1!A2": "=A1*21"})), &created, None)
        .unwrap();
    let Outcome::Edited(edited) = called.outcome else {
        panic!("the call edited nothing: {:?}", called.outcome);
    };
    let values: Vec<(&str, &Value)> = edited
        .changed
        .iter()
        .map(|cell| (cell.cell.as_str(), &cell.value))
        .collect();
    assert_eq!(values, [("A1", &json!(2.0)), ("A2", &json!(42.0))]);
    let opened = engine.open(&saved.unwrap()).unwrap();
    let xlsx = engine.save(&opened.encoded).unwrap();
    assert_eq!(Book::load(&xlsx).unwrap().shown(0, 2, 1), "42");
    let told = engine.changed(&created, &xlsx, HEADING, PATH).unwrap();
    assert!(told.is_some_and(|told| told.contains("A2")));
    let charted = archive::tests::archive(&[(CHART_PART, b"<x/>")]);
    assert_eq!(engine.inspect(&charted).unwrap(), [CHARTS]);
}

#[test_case(&format!("={}1", "-".repeat(MAX_FORMULA_CHARS - 2)) ; "a_chain_of_signs")]
#[test_case(&format!("=1{}", "%".repeat(MAX_FORMULA_CHARS - 2)) ; "a_chain_of_percents")]
#[test_case(&format!("={}1", "1+".repeat(MAX_FORMULA_CHARS / 2 - 1)) ; "a_chain_of_sums")]
#[test_case(&format!("={}1", "1&".repeat(MAX_FORMULA_CHARS / 2 - 1)) ; "a_chain_of_joins")]
#[test_case(&format!("={}1", "1=".repeat(MAX_FORMULA_CHARS / 2 - 1)) ; "a_chain_of_comparisons")]
#[test_case(&format!("={}1{}", "IF(1,".repeat(MAX_FORMULA_NESTING), ",0)".repeat(MAX_FORMULA_NESTING)) ; "nested_functions")]
#[test_case(&format!("={}1{}", "LET(x,".repeat(MAX_FORMULA_NESTING), ",x)".repeat(MAX_FORMULA_NESTING)) ; "nested_names")]
#[test_case(&format!("={}{}1{}", "(".repeat(MAX_FORMULA_NESTING), "-".repeat(8_000), ")".repeat(MAX_FORMULA_NESTING)) ; "nested_parentheses_around_signs")]
fn the_deepest_formulas_within_the_limits_compute_save_and_open_again(formula: &str) {
    let engine = Engine::Entry(LIMITS);
    let (_, saved) = engine
        .call(set(json!({"Q1!A1": formula})), &created(), None)
        .unwrap();
    engine.open(&saved.unwrap()).unwrap();
}

/// IronCalc keeps `1^1^1` as `(1^1)^1`, a level deeper with each power after the second.
#[test]
fn a_formula_kept_deeper_than_the_limits_is_refused() {
    let chain = format!("={}1", "1^".repeat(MAX_FORMULA_NESTING + 2));
    assert_eq!(
        Engine::Entry(LIMITS)
            .call(set(json!({"Q1!A1": chain})), &created(), None)
            .unwrap_err(),
        SheetError::FormulaTooDeep(format!("{SHEET}!A1"))
    );
}

#[test]
fn a_workbook_computing_past_the_time_limit_is_refused() {
    assert_eq!(
        Engine::Entry(SHORT).open(&slow(&created())).err(),
        Some(SheetError::TimeLimit(SHORT.time.as_secs()))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_workbook_computing_past_the_memory_cap_is_refused() {
    assert_eq!(
        Engine::Entry(SMALL)
            .call(set(doubling()), &created(), None)
            .unwrap_err(),
        SheetError::MemoryLimit(SMALL_MEBIBYTES)
    );
}

/// A frame refuses bytes after it, so text the output holds and an answer read from it means the
/// text came first.
#[test]
fn what_the_engine_prints_stays_before_its_answer() {
    let dated = with_sheet(&created(), DATED_CELL);
    let head = process::request(&LIMITS, Job::Open).unwrap();
    let output = output(frame::stamp(), &head, &[&dated]);
    assert!(
        output
            .windows(PRINTED.len())
            .any(|window| window == PRINTED),
        "{}",
        String::from_utf8_lossy(&output)
    );
    assert!(matches!(answer_of(&output), Ok(Answer::Opened(_))));
    Engine::Entry(LIMITS).open(&dated).unwrap();
}

/// The engine sits in the middle of reading a request larger than a pipe holds once the write of
/// its first part returns.
#[cfg(target_os = "linux")]
#[test]
fn the_engine_holds_itself_to_its_limits_before_it_reads_a_request() {
    let mut framed = Vec::new();
    frame::write(&mut framed, &vec![b' '; 2 * PAST_A_PIPE], &[]).unwrap();
    let mut child = entry_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&framed[..PAST_A_PIPE])
        .unwrap();
    let limits = fs::read_to_string(format!("/proc/{}/limits", child.id())).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    let data = limits
        .lines()
        .find(|line| line.starts_with(DATA_LIMIT))
        .unwrap();
    let memory = LIMITS.memory.to_string();
    assert!(
        data.split_whitespace().any(|value| value == memory),
        "{data}"
    );
}

#[test]
fn a_request_of_another_build_is_answered_with_a_restart() {
    let head = process::request(&LIMITS, Job::Open).unwrap();
    let output = output(OTHER_BUILD, &head, &[&created()]);
    assert_eq!(answer_of(&output).unwrap_err(), SheetError::Restart);
}

#[test]
fn an_engine_that_ends_without_an_answer_fails_the_job() {
    let error = process::run(entry(CRASH), &LIMITS, Job::Open, &[&created()]).unwrap_err();
    let SheetError::EngineFailed(message) = error else {
        panic!("{error}");
    };
    assert!(
        message.starts_with(&frame::FrameError::Missing.to_string()),
        "{message}"
    );
}

#[test_case(Job::Open, 0 ; "an_open_without_its_workbook")]
#[test_case(Job::Save, 2 ; "a_save_of_two")]
#[test_case(Job::Changed { heading: HEADING.to_owned(), path: PATH.to_owned() }, 1 ; "a_comparison_of_one")]
fn a_job_given_other_workbooks_than_it_takes_is_refused(job: Job, count: usize) {
    let created = created();
    let workbooks = vec![created.as_slice(); count];
    assert_eq!(answer(job, &workbooks).unwrap_err(), mismatched());
}
