use std::fs;
use std::io::{Cursor, Read, Write};

use caudra_agent::code::sheet::MAX_ENGINE_BYTES;
use caudra_agent::code::sheet::book::{Book, CellInput};
use http::header::CACHE_CONTROL;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;
use url::form_urlencoded;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::super::BODY_LIMIT;
use super::super::files::{STALE, hash};
use super::{DOWNLOAD_TICKET, FILE, Fixture, ticket_url};
use crate::routes::NO_STORE;
use crate::test_server::Reply;
use crate::workbench::sheets::{LOSSY, SHEET_DROPPED_HEADER, SHEET_HASH_HEADER};

const BOOK: &str = "budget.xlsx";
const OPENDOCUMENT_BOOK: &str = "budget.ods";
const MISSING_BOOK: &str = "missing.xlsx";
const SHEET: &str = "sheet";
const STALE_HASH: &str = "stale";
const TICKET_FIELD: &str = "&ticket=";
const CHART_PART: &str = "xl/charts/chart1.xml";
const CHARTS: &str = "charts";
const CELLS: [(i32, i32, &str); 4] = [
    (1, 1, "Item"),
    (1, 2, "Cost"),
    (2, 2, "1200"),
    (3, 2, "=B2*2"),
];
const COST: (i32, i32) = (2, 2);
const TOTAL: (i32, i32) = (3, 2);
const RAISED_COST: &str = "1500";
const RAISED_TOTAL: &str = "3000";
/// A byte that starts no workbook in the engine's encoding.
const NOT_ENGINE: u8 = b'x';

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

fn save_query(path: &str, expected_hash: &str) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("path", path)
        .append_pair("expected_hash", expected_hash)
        .finish();
    format!("{SHEET}?{query}")
}

fn save(fixture: &Fixture, path: &str, expected_hash: &str, body: Vec<u8>) -> Reply {
    let url = fixture.url(&save_query(path, expected_hash));
    fixture.server.send(Method::PUT, &url, |request| {
        request.bearer_auth(&fixture.token).body(body)
    })
}

/// `book` in the engine's encoding, with the cost raised to [`RAISED_COST`].
fn raised(mut book: Book) -> Vec<u8> {
    book.set(0, COST.0, COST.1, &CellInput::Typed(RAISED_COST.to_owned()))
        .unwrap();
    book.to_bytes()
}

#[test]
fn a_saved_workbook_reads_back_as_the_viewer_left_it() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(BOOK), workbook()).unwrap();
    let opened = fixture.send_raw(Method::GET, &format!("sheet?path={BOOK}"), None);

    let reply = save(
        &fixture,
        BOOK,
        opened.headers[SHEET_HASH_HEADER].to_str().unwrap(),
        raised(Book::from_bytes(&opened.body).unwrap()),
    );

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let saved = hash(&fs::read(fixture.root.path().join(BOOK)).unwrap());
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({"hash": saved})
    );
    assert_eq!(reply.headers[SHEET_HASH_HEADER], saved.as_str());
    let reread = fixture.send_raw(Method::GET, &format!("sheet?path={BOOK}"), None);
    assert_eq!(reread.headers[SHEET_HASH_HEADER], saved.as_str());
    let book = Book::from_bytes(&reread.body).unwrap();
    assert_eq!(book.shown(0, COST.0, COST.1), RAISED_COST);
    assert_eq!(book.shown(0, TOTAL.0, TOTAL.1), RAISED_TOTAL);
}

#[test_case(BOOK, false, Some(STALE_HASH), StatusCode::PRECONDITION_FAILED, Some(STALE) ; "a_stale_hash")]
#[test_case(BOOK, true, None, StatusCode::CONFLICT, Some(LOSSY) ; "a_file_with_features_the_engine_drops")]
#[test_case(OPENDOCUMENT_BOOK, false, None, StatusCode::UNPROCESSABLE_ENTITY, None ; "an_opendocument_spreadsheet")]
#[test_case(FILE, false, None, StatusCode::UNPROCESSABLE_ENTITY, None ; "a_file_that_is_no_workbook")]
fn a_refused_save_leaves_the_file_as_it_was(
    path: &str,
    chart: bool,
    expected_hash: Option<&str>,
    status: StatusCode,
    message: Option<&str>,
) {
    let fixture = Fixture::new();
    let file = fixture.root.path().join(path);
    let xlsx = match chart {
        true => with_chart(&workbook()),
        false => workbook(),
    };
    let before = match path {
        FILE => fs::read(&file).unwrap(),
        _ => xlsx.clone(),
    };
    fs::write(&file, &before).unwrap();

    let reply = save(
        &fixture,
        path,
        expected_hash.unwrap_or(&hash(&before)),
        raised(Book::load(&xlsx).unwrap()),
    );

    assert_eq!(reply.status, status, "{}", reply.body);
    if let Some(message) = message {
        assert!(reply.body.contains(message), "{}", reply.body);
    }
    if chart {
        assert!(reply.body.contains(CHARTS), "{}", reply.body);
    }
    assert_eq!(fs::read(&file).unwrap(), before);
}

#[test]
fn a_save_never_makes_a_file() {
    let fixture = Fixture::new();
    let xlsx = workbook();

    let reply = save(
        &fixture,
        MISSING_BOOK,
        &hash(&xlsx),
        raised(Book::load(&xlsx).unwrap()),
    );

    assert_eq!(reply.status, StatusCode::NOT_FOUND, "{}", reply.body);
    assert!(!fixture.root.path().join(MISSING_BOOK).exists());
}

/// The engine's bound caps a save's body, not the workbench's smaller limit, and the server
/// refuses a body past it before buffering it whole.
#[test_case(BODY_LIMIT + 1, StatusCode::UNPROCESSABLE_ENTITY ; "past_the_workbench_limit")]
#[test_case(MAX_ENGINE_BYTES as usize + 1, StatusCode::PAYLOAD_TOO_LARGE ; "past_the_engine_bound")]
fn a_body_is_bounded_by_the_engine_encoding(size: usize, status: StatusCode) {
    let fixture = Fixture::new();
    let xlsx = workbook();
    fs::write(fixture.root.path().join(BOOK), &xlsx).unwrap();

    let reply = save(&fixture, BOOK, &hash(&xlsx), vec![NOT_ENGINE; size]);

    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(fs::read(fixture.root.path().join(BOOK)).unwrap(), xlsx);
}

/// Only a signed-in page changes a file: the ticket a frame holds opens the file to read it,
/// never to save it.
#[test_case(false, StatusCode::UNAUTHORIZED ; "without_a_credential")]
#[test_case(true, StatusCode::NOT_FOUND ; "with_a_frame_ticket")]
fn a_save_without_access_to_change_the_worktree_is_refused(frame: bool, status: StatusCode) {
    let fixture = Fixture::new();
    let xlsx = workbook();
    fs::write(fixture.root.path().join(BOOK), &xlsx).unwrap();
    let query = save_query(BOOK, &hash(&xlsx));
    let url = match frame {
        true => {
            let download = ticket_url(&fixture, DOWNLOAD_TICKET, json!({"path": BOOK}));
            let (_, ticket) = download.split_once(TICKET_FIELD).unwrap();
            fixture.frame_url(&format!("{query}{TICKET_FIELD}{ticket}"))
        }
        false => fixture.url(&query),
    };

    let reply = fixture.server.send(Method::PUT, &url, |request| {
        request.body(raised(Book::load(&xlsx).unwrap()))
    });

    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(fs::read(fixture.root.path().join(BOOK)).unwrap(), xlsx);
}
