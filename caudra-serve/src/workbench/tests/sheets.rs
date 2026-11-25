use std::fs;
use std::io::{Cursor, Read, Write};

use caudra_agent::code::sheet::book::{Book, CellInput};
use http::header::CACHE_CONTROL;
use http::{Method, StatusCode};
use test_case::test_case;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::super::files::hash;
use super::{FILE, Fixture};
use crate::routes::NO_STORE;
use crate::workbench::sheets::{SHEET_DROPPED_HEADER, SHEET_HASH_HEADER};

const BOOK: &str = "budget.xlsx";
const CHART_PART: &str = "xl/charts/chart1.xml";
const CHARTS: &str = "charts";
const CELLS: [(i32, i32, &str); 4] = [
    (1, 1, "Item"),
    (1, 2, "Cost"),
    (2, 2, "1200"),
    (3, 2, "=B2*2"),
];

/// A workbook whose first sheet holds [`CELLS`].
fn workbook() -> Vec<u8> {
    let mut book = Book::create(&["Q1".to_owned()]).unwrap();
    for (row, column, input) in CELLS {
        book.set(0, row, column, &CellInput::Typed(input.to_owned()))
            .unwrap();
    }
    book.evaluate().unwrap();
    book.save().unwrap()
}

fn with_chart(xlsx: &[u8]) -> Vec<u8> {
    let mut source = ZipArchive::new(Cursor::new(xlsx)).unwrap();
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..source.len() {
        let mut part = source.by_index(index).unwrap();
        let name = part.name().unwrap().into_owned();
        let mut contents = Vec::new();
        part.read_to_end(&mut contents).unwrap();
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&contents).unwrap();
    }
    writer
        .start_file(CHART_PART, SimpleFileOptions::default())
        .unwrap();
    writer.write_all(b"<x/>").unwrap();
    writer.finish().unwrap().into_inner()
}

#[test_case(false, "" ; "a_plain_workbook")]
#[test_case(true, CHARTS ; "a_workbook_with_a_chart")]
fn a_workbook_reaches_the_engine_with_its_hash_and_what_it_leaves_out(chart: bool, dropped: &str) {
    let fixture = Fixture::new();
    let xlsx = match chart {
        true => with_chart(&workbook()),
        false => workbook(),
    };
    fs::write(fixture.root.path().join(BOOK), &xlsx).unwrap();

    let reply = fixture.send_raw(Method::GET, &format!("sheet?path={BOOK}"), None);

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[SHEET_HASH_HEADER], hash(&xlsx).as_str());
    assert_eq!(reply.headers[SHEET_DROPPED_HEADER], dropped);
    assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
    let book = Book::from_bytes(&reply.body).unwrap();
    assert_eq!(book.shown(0, 1, 1), "Item");
    assert_eq!(book.shown(0, 3, 2), "2400");
}

#[test_case(FILE, StatusCode::UNPROCESSABLE_ENTITY ; "a_file_that_is_no_workbook")]
#[test_case("missing.xlsx", StatusCode::NOT_FOUND ; "a_missing_file")]
#[test_case("../outside.xlsx", StatusCode::FORBIDDEN ; "a_file_outside_the_worktree")]
#[test_case("", StatusCode::BAD_REQUEST ; "no_path")]
fn a_workbook_the_engine_cannot_load_is_refused(path: &str, status: StatusCode) {
    let fixture = Fixture::new();
    let reply = fixture.get(&format!("sheet?path={path}"));
    assert_eq!(reply.status, status, "{}", reply.body);
}
