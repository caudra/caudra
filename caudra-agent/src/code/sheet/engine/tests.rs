use std::env;
#[cfg(target_os = "linux")]
use std::fs;
use std::io::Cursor;
#[cfg(target_os = "linux")]
use std::io::Write;
use std::process::{Command, ExitCode, Stdio, exit};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use test_case::test_case;

use super::testing::{
    PAST_THE_VIEWER, PATH, PROMPTLY, SHEET, SHORT, WRITTEN_TERM_CHARS, created, endless, holding,
    past_the_viewer, quoted_at_the_limit, recursing, set, slow, summed, with_rows, with_sheet,
    written_past_the_limit,
};
#[cfg(any(target_os = "linux", windows))]
use super::testing::{SMALL, SMALL_MEBIBYTES, doubling};
use super::*;
use crate::code::sheet::MAX_CELLS;
use crate::code::sheet::book::{CellInput, CellNumber};
use crate::code::sheet::formula::{MAX_FORMULA_CHARS, MAX_FORMULA_NESTING};
use crate::engine::frame::{self, FrameError};
use crate::engine::process::Slot;
use crate::engine::testing;

/// The environment variable that has [`the_engine_process`] run the engine.
const ENTRY_MARKER: &str = "CAUDRA_TEST_SHEET_ENGINE";
const ENTRY_TEST: &str = "the_engine_process";
const RUN: &str = "run";
/// Has [`the_engine_process`] end before it answers, as an engine that crashed.
const CRASH: &str = "crash";
const CRASHED: i32 = 3;
const CHART_PART: &str = "xl/charts/chart1.xml";
const CHARTS: &str = "charts";
const HEADING: &str = "# Sheet changed";
const OTHER_BUILD: &str = "caudra/0.0.1 (linux; x86_64; 0000000)";
/// What IronCalc prints for a cell of a type it does not read.
const PRINTED: &[u8] = b"Invalid type (d) in Q1!A1";
const DATED_CELL: &str = "<c r=\"A1\" t=\"d\"><v>2024-01-31T00:00:00</v></c>";
/// Calls of a LAMBDA that calls itself far past what the engine's stack holds: a release build's
/// overflowed at 17,032.
const PAST_THE_STACK: u32 = 100_000;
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
    testing::entry_command(&format!("{module}::{ENTRY_TEST}"), ENTRY_MARKER, marker)
}

/// The engine's process when this test binary runs as one, and otherwise nothing. It ends the
/// process right after its answer, so libtest's own report never follows the frame.
#[test]
fn the_engine_process() {
    match env::var(ENTRY_MARKER).as_deref() {
        Ok(CRASH) => exit(CRASHED),
        Ok(_) => exit(i32::from(process::main::<Sheets>() != ExitCode::SUCCESS)),
        Err(_) => {}
    }
}

/// Everything the engine's process writes to standard output for a request stamped `stamp`.
fn output(stamp: &str, head: &[u8], workbooks: &[&[u8]]) -> Vec<u8> {
    let mut child = entry_command()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    frame::write_stamped(
        &mut child.stdin.take().unwrap(),
        &Sheets::SPEC.frame,
        stamp,
        head,
        workbooks,
    )
    .unwrap();
    child.wait_with_output().unwrap().stdout
}

fn answer_of(output: &[u8]) -> Result<Answer, SheetError> {
    let frame = frame::read(&mut Cursor::new(output), &Sheets::SPEC.frame).unwrap();
    serde_json::from_slice(&frame.head).unwrap()
}

#[test]
fn an_open_that_asks_gives_every_bit_of_each_number_across_the_process() {
    let xlsx = with_sheet(
        &created(),
        "<c r=\"A1\"><f>0.1+0.2</f></c><c r=\"B1\"><f>2^-1074</f></c><c r=\"C1\"><f>1/3*1E+300</f></c>",
    );
    let mut numbers = Engine::Entry(LIMITS).open(&xlsx, true).unwrap().numbers;
    numbers.sort_by_key(|number| number.column);
    let exact = [0.1 + 0.2, f64::from_bits(1), 1.0 / 3.0 * 1e300];
    let expected: Vec<CellNumber> = (1..)
        .zip(exact)
        .map(|(column, value)| CellNumber {
            sheet: 0,
            row: 1,
            column,
            value,
        })
        .collect();
    assert_eq!(numbers, expected);
    assert!(
        Engine::Entry(LIMITS)
            .open(&xlsx, false)
            .unwrap()
            .numbers
            .is_empty()
    );
}

#[test]
fn every_job_runs_in_the_engine_process() {
    let engine = Engine::Entry(LIMITS);
    let created = created();
    let (called, saved) = engine
        .call(
            set(json!({"Q1!A1": 2, "Q1!A2": "=A1*21"})),
            &created,
            None,
            &never,
        )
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
    let opened = engine.open(&saved.unwrap(), false).unwrap();
    let xlsx = engine.save(&opened.encoded).unwrap();
    assert_eq!(Book::load(&xlsx).unwrap().shown(0, 2, 1), "42");
    let told = engine.changed(&created, &xlsx, HEADING, PATH).unwrap();
    assert!(told.is_some_and(|told| told.contains("A2")));
    let charted = archive::tests::archive(&[(CHART_PART, b"<x/>")]);
    assert_eq!(engine.inspect(&charted, &never).unwrap(), [CHARTS]);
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
        .call(set(json!({"Q1!A1": formula})), &created(), None, &never)
        .unwrap();
    engine.open(&saved.unwrap(), false).unwrap();
}

/// IronCalc keeps `1^1^1` as `(1^1)^1`, a level deeper with each power after the second.
#[test]
fn a_formula_kept_deeper_than_the_limits_is_refused() {
    let chain = format!("={}1", "1^".repeat(MAX_FORMULA_NESTING + 2));
    assert_eq!(
        Engine::Entry(LIMITS)
            .call(set(json!({"Q1!A1": chain})), &created(), None, &never)
            .unwrap_err(),
        SheetError::FormulaTooDeep(format!("{SHEET}!A1"))
    );
}

/// `Q1!B3` summed to exactly as many characters as the limit lets in as typed. IronCalc keeps and
/// a save writes each as `'Q1'!B3`, since `Q1` also names a cell, so the formula a save writes is
/// past the limit, and typing it is refused for that.
#[test]
fn a_formula_past_the_limits_as_a_save_writes_it_is_refused_where_it_is_typed() {
    let typed = quoted_at_the_limit();
    let mut book = Book::load(&created()).unwrap();
    assert_eq!(
        book.set(0, 1, 1, &CellInput::Typed(typed.clone())),
        Err(written_past_the_limit())
    );
    assert_eq!(
        Engine::Entry(LIMITS)
            .call(set(json!({"Q1!A1": typed})), &created(), None, &never)
            .unwrap_err(),
        written_past_the_limit()
    );
}

/// A workbook another program saved holding in A1 a formula exactly at the limit as the file
/// holds it, which IronCalc keeps and a save writes past it. It opens and says why no save goes
/// through, an edit of another cell is refused naming A1, and one that shortens A1's formula saves.
#[test]
fn a_workbook_holding_a_formula_a_save_writes_past_the_limits_opens_and_saves_once_it_fits() {
    let xlsx = holding(&quoted_at_the_limit());
    let engine = Engine::Entry(LIMITS);
    assert_eq!(
        engine.open(&xlsx, false).unwrap().save_refused,
        Some(written_past_the_limit())
    );
    assert_eq!(
        engine
            .call(set(json!({"Q1!C1": 5})), &xlsx, None, &never)
            .unwrap_err(),
        written_past_the_limit()
    );
    let (_, saved) = engine
        .call(set(json!({"Q1!A1": "=Q1!B3"})), &xlsx, None, &never)
        .unwrap();
    assert_eq!(
        engine.open(&saved.unwrap(), false).unwrap().save_refused,
        None
    );
}

/// A formula a save writes in exactly as many characters as the limit lets in opens, takes an edit
/// of another cell and saves.
#[test]
fn a_formula_a_save_writes_at_the_limit_opens_and_saves() {
    let terms = MAX_FORMULA_CHARS / WRITTEN_TERM_CHARS - 1;
    let rest = MAX_FORMULA_CHARS - (terms * WRITTEN_TERM_CHARS - 1);
    let xlsx = holding(&format!("{}+{}", summed(terms), "1".repeat(rest - 1)));
    let engine = Engine::Entry(LIMITS);
    assert_eq!(engine.open(&xlsx, false).unwrap().save_refused, None);
    let (_, saved) = engine
        .call(set(json!({"Q1!C1": 5})), &xlsx, None, &never)
        .unwrap();
    assert_eq!(
        engine.open(&saved.unwrap(), false).unwrap().save_refused,
        None
    );
}

/// A workbook with a cell fewer than the bound lets in, nearly all of them in one array formula
/// down column B, opens, takes an edit of A1 and saves, the bounds checking the file it loads
/// and the one it saves. The file holds either a cell for each the formula fills, as Excel writes
/// it, or the formula's alone, whose range IronCalc fills when it computes it and then saves a
/// cell for each.
#[test_case(true ; "a_cell_for_each")]
#[test_case(false ; "the_formula_alone")]
fn a_workbook_within_the_cell_bound_with_a_large_array_formula_opens_and_saves(every_cell: bool) {
    let last = MAX_CELLS - 2;
    let filled: String = match every_cell {
        true => (2..=last)
            .map(|row| format!("<row r=\"{row}\"><c r=\"B{row}\"><v>{row}</v></c></row>"))
            .collect(),
        false => String::new(),
    };
    let rows = format!(
        "<row r=\"1\"><c r=\"A1\"><v>1</v></c><c r=\"B1\"><f t=\"array\" ref=\"B1:B{last}\">ROW(C1:C{last})</f><v>1</v></c></row>{filled}"
    );
    let (called, saved) = Engine::InProcess
        .call(
            set(json!({"Q1!A1": 2})),
            &with_rows(&created(), &rows),
            None,
            &never,
        )
        .unwrap();
    assert!(matches!(called.outcome, Outcome::Edited(_)), "{called:?}");
    assert!(saved.is_some());
}

/// A workbook whose cells and array formula each stay within the cell bound, a cell past half of
/// it down column A and a formula over as many down column B, holds more than the bound once the
/// formula fills its range as it computes: it is refused as it opens, as its next edit or save
/// would be.
#[test]
fn a_workbook_an_array_formula_takes_past_the_cell_bound_is_refused_as_it_opens() {
    let last = MAX_CELLS / 2 + 1;
    let plain: String = (2..=last)
        .map(|row| format!("<row r=\"{row}\"><c r=\"A{row}\"><v>{row}</v></c></row>"))
        .collect();
    let rows = format!(
        "<row r=\"1\"><c r=\"A1\"><v>1</v></c><c r=\"B1\"><f t=\"array\" ref=\"B1:B{last}\">ROW(C1:C{last})</f><v>1</v></c></row>{plain}"
    );
    assert_eq!(
        Engine::InProcess
            .open(&with_rows(&created(), &rows), false)
            .err(),
        Some(SheetError::TooManyCells)
    );
}

#[test]
fn a_workbook_computing_past_the_time_limit_is_refused() {
    assert_eq!(
        Engine::Entry(SHORT).open(&slow(&created()), false).err(),
        Some(SheetError::TimeLimit(SHORT.time.as_secs()))
    );
}

/// This test binary allocates with the system's allocator, so the arena that caps the engine on
/// macOS holds nothing here.
#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_workbook_computing_past_the_memory_cap_is_refused() {
    assert_eq!(
        Engine::Entry(SMALL)
            .call(set(doubling()), &created(), None, &never)
            .unwrap_err(),
        SheetError::MemoryLimit(SMALL_MEBIBYTES)
    );
}

/// A frame refuses bytes after it, so text the output holds and an answer read from it means the
/// text came first.
#[test]
fn what_the_engine_prints_stays_before_its_answer() {
    let dated = with_sheet(&created(), DATED_CELL);
    let head = process::request::<Sheets>(&LIMITS, Job::Open { numbers: false }).unwrap();
    let output = output(frame::stamp(), &head, &[&dated]);
    assert!(
        output
            .windows(PRINTED.len())
            .any(|window| window == PRINTED),
        "{}",
        String::from_utf8_lossy(&output)
    );
    assert!(matches!(answer_of(&output), Ok(Answer::Opened { .. })));
    Engine::Entry(LIMITS).open(&dated, false).unwrap();
}

/// The engine sits in the middle of reading a request larger than a pipe holds once the write of
/// its first part returns. One that mimalloc's arena holds, as on macOS, sets no data limit,
/// which would count the whole arena as used.
#[cfg(target_os = "linux")]
#[test_case(false ; "under_its_data_limit")]
#[test_case(true ; "with_no_data_limit_once_the_arena_holds_it")]
fn the_engine_holds_itself_to_its_limits_before_it_reads_a_request(arena: bool) {
    let mut framed = Vec::new();
    frame::write(
        &mut framed,
        &Sheets::SPEC.frame,
        &vec![b' '; 2 * PAST_A_PIPE],
        &[],
    )
    .unwrap();
    let mut command = entry_command();
    if arena {
        command.envs(process::arena(&Sheets::SPEC, &LIMITS));
    }
    let mut child = command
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
    assert_eq!(
        data.split_whitespace().any(|value| value == memory),
        !arena,
        "{data}"
    );
}

#[test]
fn a_request_of_another_build_is_answered_with_a_restart() {
    let head = process::request::<Sheets>(&LIMITS, Job::Open { numbers: false }).unwrap();
    let output = output(OTHER_BUILD, &head, &[&created()]);
    assert_eq!(answer_of(&output).unwrap_err(), SheetError::Restart);
}

#[test]
fn an_engine_that_ends_without_an_answer_fails_the_job() {
    let error = process::run::<Sheets>(
        entry(CRASH),
        &LIMITS,
        Job::Open { numbers: false },
        &[&created()],
        &never,
    )
    .unwrap_err();
    let SheetError::EngineFailed(message) = error else {
        panic!("{error}");
    };
    assert!(
        message.starts_with(&FrameError::Missing.to_string()),
        "{message}"
    );
}

/// A workbook with formulas past what the web viewer's engine takes opens for it as a read-only
/// copy that names them, and a save from the viewer over it is refused naming them too.
#[test]
fn a_workbook_past_the_web_viewers_engine_opens_read_only_and_refuses_its_saves() {
    let engine = Engine::Entry(LIMITS);
    let xlsx = past_the_viewer();
    let notice = engine.open(&xlsx, false).unwrap().read_only.unwrap();
    assert!(notice.contains(PAST_THE_VIEWER), "{notice}");
    assert_eq!(
        engine.replace(&xlsx).unwrap_err(),
        SheetError::ViewerReadOnly(PAST_THE_VIEWER.to_owned())
    );
}

#[test]
fn a_workbook_the_web_viewers_engine_takes_opens_and_saves_as_it_is() {
    let engine = Engine::Entry(LIMITS);
    let created = created();
    assert_eq!(engine.open(&created, false).unwrap().read_only, None);
    assert_eq!(engine.replace(&created).unwrap(), Vec::<String>::new());
}

/// A formula IronCalc recurses on past the engine's stack ends the engine without an answer, and
/// the refusal names the cause.
#[test]
fn a_formula_recursing_past_the_engines_stack_is_refused_naming_it() {
    assert_eq!(
        Engine::Entry(LIMITS)
            .open(&recursing(PAST_THE_STACK), false)
            .err(),
        Some(SheetError::StackOverflow)
    );
}

#[test_case(Job::Open { numbers: false }, 0 ; "an_open_without_its_workbook")]
#[test_case(Job::Save, 2 ; "a_save_of_two")]
#[test_case(Job::Changed { heading: HEADING.to_owned(), path: PATH.to_owned() }, 1 ; "a_comparison_of_one")]
fn a_job_given_other_workbooks_than_it_takes_is_refused(job: Job, count: usize) {
    let created = created();
    let workbooks = vec![created.as_slice(); count];
    assert_eq!(answer(job, &workbooks).unwrap_err(), mismatched());
}

/// A job stopped while it computes a workbook that would take its whole time limit ends at once
/// and gives its place back, so the next job takes one without waiting.
#[test]
fn a_stopped_job_ends_at_once_and_frees_its_place() {
    let slots = Slots::new(MAX_ENGINES);
    let _others: Vec<Slot> = (1..MAX_ENGINES)
        .map(|_| slots.take(Duration::ZERO, &never).unwrap())
        .collect();
    let endless = endless(&created());
    let started = Instant::now();
    assert_eq!(
        process::placed::<Sheets>(
            &slots,
            entry_command(),
            Job::Open { numbers: false },
            &[&endless],
            &|| true
        )
        .err(),
        Some(SheetError::Cancelled)
    );
    assert!(started.elapsed() < PROMPTLY, "{:?}", started.elapsed());
    slots.take(Duration::ZERO, &never).unwrap();
}

/// With every place this binary's engines wait for taken, an engine for tests still spends its
/// whole time limit on its job, as the time-limit tests need.
#[test]
fn an_engine_for_tests_takes_no_place() {
    let _taken: Vec<Slot> = (0..MAX_ENGINES)
        .map(|_| SLOTS.take(Duration::ZERO, &never).unwrap())
        .collect();
    assert_eq!(
        Engine::Entry(SHORT).open(&slow(&created()), false).err(),
        Some(SheetError::TimeLimit(SHORT.time.as_secs()))
    );
}
