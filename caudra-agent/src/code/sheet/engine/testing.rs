//! Workbooks, calls and limits that take the engine to its limits, for the engine's own tests and
//! for those of the binary that runs it. Debug builds only.

use std::io::{Cursor, Read, Write};
use std::time::Duration;

use serde_json::{Map, Value, json};
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::process::MEBIBYTE;
use super::{Act, CallJob, LIMITS, Limits};
use crate::code::sheet::{Book, edit};

pub const SHEET: &str = "Q1";
pub const PATH: &str = "budget.xlsx";
pub const SHEET_PART: &str = "xl/worksheets/sheet1.xml";
/// A formula IronCalc computes by visiting every cell of a sheet but one column, one at a time.
pub const SLOW: &str = "=COUNTBLANK(B1:XFD1048576)";
pub const SHORT: Limits = Limits {
    time: Duration::from_secs(1),
    memory: LIMITS.memory,
};
/// How long a job stopped while it computes may take to end, its start included: far less than
/// the time [`LIMITS`] allow, even on a busy machine.
pub const PROMPTLY: Duration = Duration::from_secs(10);
pub const SMALL_MEBIBYTES: u64 = 256;
/// A memory cap a test reaches in a moment.
pub const SMALL: Limits = Limits {
    time: LIMITS.time,
    memory: SMALL_MEBIBYTES * MEBIBYTE,
};
/// A count of 163,830 empty cells. A formula that sums [`ENDLESS_TERMS`] of them visits each cell
/// that often, while what IronCalc records of the cells it visited stays small.
const ENDLESS_TERM: &str = "COUNTBLANK(B1:XFD10)";
const ENDLESS_TERMS: usize = 100;
/// Cells of that formula down column A. One took a debug build 1.7 s, so they take any machine
/// far longer than [`LIMITS`] allow.
const ENDLESS_ROWS: usize = 200;
/// The characters `REPT` starts a text that doubles each row with.
const REPEATED: usize = 30_000;
/// Rows of doubling text: the last holds far more than [`SMALL`] lets the engine hold.
const DOUBLINGS: usize = 15;

/// A new workbook of one empty sheet, [`SHEET`].
pub fn created() -> Vec<u8> {
    Book::create(&[SHEET.to_owned()]).unwrap().save().unwrap()
}

/// A call that sets `cells` in the workbook at [`PATH`].
pub fn set(cells: Value) -> CallJob {
    CallJob {
        act: Act::Edit(edit::set(cells.as_object().unwrap()).unwrap()),
        sheet: None,
        path: PATH.to_owned(),
        in_place: true,
    }
}

/// The cells of a `set` whose text doubles each row, from [`REPEATED`] characters in `Q1!A1`.
pub fn doubling() -> Value {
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
pub fn slow(xlsx: &[u8]) -> Vec<u8> {
    let formula = SLOW.trim_start_matches('=');
    with_sheet(xlsx, &format!("<c r=\"A1\"><f>{formula}</f></c>"))
}

/// `xlsx` with its first sheet computing far longer than [`LIMITS`] allow, in little memory, as
/// another program saved it. [`slow`] is slow only within [`SHORT`]: past a second, the memory
/// it takes grows quickly.
pub fn endless(xlsx: &[u8]) -> Vec<u8> {
    let formula = vec![ENDLESS_TERM; ENDLESS_TERMS].join("+");
    let rows: String = (1..=ENDLESS_ROWS)
        .map(|row| format!("<row r=\"{row}\"><c r=\"A{row}\"><f>{formula}</f></c></row>"))
        .collect();
    with_rows(xlsx, &rows)
}

/// `xlsx` with its first sheet's part replaced by one holding `cells`, a row of `<c>` elements.
pub fn with_sheet(xlsx: &[u8], cells: &str) -> Vec<u8> {
    with_rows(xlsx, &format!("<row r=\"1\">{cells}</row>"))
}

/// `xlsx` with its first sheet's part replaced by one holding `rows`, `<row>` elements.
pub fn with_rows(xlsx: &[u8], rows: &str) -> Vec<u8> {
    let markup = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><sheetData>{rows}</sheetData></worksheet>"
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
