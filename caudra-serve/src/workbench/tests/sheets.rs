use std::convert::Infallible;
use std::fs;
use std::future::ready;
use std::io::{Cursor, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::sync::mpsc;

use axum::body::Bytes;
use caudra_agent::code::sheet::book::{Book, CellInput};
use caudra_agent::code::sheet::engine::testing::{
    PAST_THE_VIEWER, holding, past_the_viewer, summed_in_groups,
};
use caudra_agent::code::sheet::formula::MAX_FORMULA_NESTING;
use caudra_agent::code::sheet::{MAX_ENGINE_BYTES, MAX_FILE_BYTES, SheetError, within_bound};
use caudra_agent::media_diff::{MediaKind, summarize};
use futures_util::{StreamExt, stream};
use http::header::{CACHE_CONTROL, CONTENT_LENGTH};
use http::{Method, StatusCode};
use reqwest::Body;
use serde_json::{Value, json};
use test_case::test_case;
use tokio::time::timeout;
use url::form_urlencoded;
use zip::write::SimpleFileOptions;
use zip::{ZipArchive, ZipWriter};

use super::super::BODY_LIMIT;
use super::super::files::{STALE, hash};
use super::{DOWNLOAD_TICKET, FILE, Fixture, git, ticket_url};
use crate::routes::NO_STORE;
use crate::test_server::{RawReply, Reply, self_path};
use crate::workbench::SHEET_CONVERT_PATH;
use crate::workbench::sheets::{
    BODY_TOO_SLOW, CONVERSION_WAIT, CONVERSIONS, CONVERSIONS_BUSY, LOSSY, MAX_CONVERSIONS,
    SHEET_DROPPED_HEADER, SHEET_HASH_HEADER, SHEET_NUMBERS_HEADER, SHEET_READ_ONLY_HEADER,
    SHEET_SAVE_REFUSED_HEADER, TAKEN, WORKBOOK_FAILED, blocking_with, refusal,
};

const BOOK: &str = "budget.xlsx";
const COPY_BOOK: &str = "budget (copy).xlsx";
const NESTED_COPY_BOOK: &str = "copies/budget.xlsx";
const OUTSIDE_BOOK: &str = "../outside.xlsx";
const OPENDOCUMENT_BOOK: &str = "budget.ods";
const MISSING_BOOK: &str = "missing.xlsx";
const FOLDER_BOOK: &str = "folder.xlsx";
#[cfg(unix)]
const LINKED_BOOK: &str = "linked.xlsx";
#[cfg(unix)]
const DANGLING_BOOK: &str = "dangling.xlsx";
const BELOW_A_FILE_BOOK: &str = "budget.xlsx/inside.xlsx";
const PATH_FIELD: &str = "path";
const EXPECTED_HASH_FIELD: &str = "expected_hash";
const SHEET: &str = "sheet";
const STALE_HASH: &str = "stale";
const TICKET_FIELD: &str = "&ticket=";
const CHART_PART: &str = "xl/charts/chart1.xml";
const CHARTS: &str = "charts";
const NUMBERS_QUERY: &str = "?numbers=true";
/// A cell's sheet, row and column as 32-bit integers, then its number's 64 bits.
const NUMBER_RECORD_BYTES: usize = 20;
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
const TOTAL_IN_FILE: &str = "cell B3 of xl/worksheets/sheet1.xml";
const TOTAL_IN_ENGINE: &str = "Q1!B3";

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

fn sheet_query(pairs: &[(&str, &str)]) -> String {
    let query = form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs)
        .finish();
    format!("{SHEET}?{query}")
}

fn save_query(path: &str, expected_hash: &str) -> String {
    sheet_query(&[(PATH_FIELD, path), (EXPECTED_HASH_FIELD, expected_hash)])
}

fn put(fixture: &Fixture, query: &str, body: Vec<u8>) -> Reply {
    let url = fixture.url(query);
    fixture.server.send(Method::PUT, &url, |request| {
        request.bearer_auth(&fixture.token).body(body)
    })
}

fn save(fixture: &Fixture, path: &str, expected_hash: &str, body: Vec<u8>) -> Reply {
    put(fixture, &save_query(path, expected_hash), body)
}

fn copy(fixture: &Fixture, path: &str, body: Vec<u8>) -> Reply {
    put(fixture, &sheet_query(&[(PATH_FIELD, path)]), body)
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

/// [`workbook`] with a total IronCalc writes back deeper than Excel lets a formula nest, as the
/// web viewer's engine sends it: it keeps `1^1^1` as `(1^1)^1`.
fn too_deep() -> Book {
    let mut book = Book::load(&workbook()).unwrap();
    let chain = format!("={}1", "1^".repeat(MAX_FORMULA_NESTING + 2));
    book.set_unchecked(0, TOTAL.0, TOTAL.1, &chain).unwrap();
    book.evaluate().unwrap();
    book
}

#[test]
fn a_workbook_past_the_formula_limits_does_not_reach_the_engine() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(BOOK), too_deep().save().unwrap()).unwrap();

    let reply = fixture.get(&format!("sheet?path={BOOK}"));

    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    let refusal = SheetError::FormulaTooDeep(TOTAL_IN_FILE.to_owned()).to_string();
    assert!(reply.body.contains(&refusal), "{}", reply.body);
}

#[test]
fn a_save_past_the_formula_limits_leaves_the_file_as_it_was() {
    let fixture = Fixture::new();
    let file = fixture.root.path().join(BOOK);
    let xlsx = workbook();
    fs::write(&file, &xlsx).unwrap();

    let reply = save(&fixture, BOOK, &hash(&xlsx), too_deep().to_bytes());

    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    let refusal = SheetError::FormulaTooDeep(TOTAL_IN_ENGINE.to_owned()).to_string();
    assert!(reply.body.contains(&refusal), "{}", reply.body);
    assert_eq!(fs::read(&file).unwrap(), xlsx);
}

/// A workbook holding a formula a save writes past Excel's limits, and the viewer's engine takes,
/// reaches the engine with why a save is refused, and a save that still holds the formula is
/// refused for that reason.
#[test]
fn a_workbook_a_save_would_refuse_reaches_the_engine_with_why() {
    let fixture = Fixture::new();
    let file = fixture.root.path().join(BOOK);
    let (formula, refusal) = summed_in_groups();
    let xlsx = holding(&formula);
    fs::write(&file, &xlsx).unwrap();
    let refusal = refusal.to_string();

    let opened = fixture.send_raw(Method::GET, &format!("sheet?path={BOOK}"), None);

    assert_eq!(opened.status, StatusCode::OK);
    let carried: String = form_urlencoded::byte_serialize(refusal.as_bytes()).collect();
    assert_eq!(opened.headers[SHEET_SAVE_REFUSED_HEADER], carried.as_str());
    let reply = save(&fixture, BOOK, &hash(&xlsx), opened.body);
    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
    assert!(reply.body.contains(&refusal), "{}", reply.body);
    assert_eq!(fs::read(&file).unwrap(), xlsx);
}

/// A workbook with formulas past what the viewer's engine takes reaches it as a read-only copy
/// with a notice naming them, and a save of that copy over the file is refused, naming them too.
#[test]
fn a_workbook_past_the_viewers_engine_reaches_it_read_only_and_no_save_replaces_it() {
    let fixture = Fixture::new();
    let file = fixture.root.path().join(BOOK);
    let xlsx = past_the_viewer();
    fs::write(&file, &xlsx).unwrap();

    let opened = fixture.send_raw(Method::GET, &format!("sheet?path={BOOK}"), None);

    assert_eq!(opened.status, StatusCode::OK);
    let notice: String = form_urlencoded::parse(opened.headers[SHEET_READ_ONLY_HEADER].as_bytes())
        .map(|(text, _)| text.into_owned())
        .collect();
    assert!(notice.contains(PAST_THE_VIEWER), "{notice}");
    let reply = save(&fixture, BOOK, &hash(&xlsx), opened.body);
    assert_eq!(reply.status, StatusCode::CONFLICT, "{}", reply.body);
    let refusal = SheetError::ViewerReadOnly(PAST_THE_VIEWER.to_owned()).to_string();
    assert!(reply.body.contains(&refusal), "{}", reply.body);
    assert_eq!(fs::read(&file).unwrap(), xlsx);
}

#[test]
fn a_workbook_the_viewers_engine_takes_reaches_it_without_a_notice() {
    let fixture = Fixture::new();
    fs::write(fixture.root.path().join(BOOK), workbook()).unwrap();
    let opened = fixture.send_raw(Method::GET, &format!("sheet?path={BOOK}"), None);
    assert_eq!(opened.headers[SHEET_READ_ONLY_HEADER], "");
}

/// A save checks the file before the engine reads the body, so a body it cannot read never hides
/// a missing file, a stale hash, an entry in the way of a copy or a path no copy can take.
#[test_case(MISSING_BOOK, Some(STALE_HASH), StatusCode::NOT_FOUND, None ; "a_missing_file")]
#[test_case(BOOK, Some(STALE_HASH), StatusCode::PRECONDITION_FAILED, Some(STALE) ; "a_stale_hash")]
#[test_case(BOOK, None, StatusCode::CONFLICT, Some(TAKEN) ; "a_file_in_the_way_of_a_copy")]
#[test_case(FOLDER_BOOK, None, StatusCode::CONFLICT, Some(TAKEN) ; "a_folder_in_the_way_of_a_copy")]
#[cfg_attr(unix, test_case(LINKED_BOOK, None, StatusCode::CONFLICT, Some(TAKEN) ; "a_link_in_the_way_of_a_copy"))]
#[cfg_attr(unix, test_case(DANGLING_BOOK, None, StatusCode::CONFLICT, Some(TAKEN) ; "a_dangling_link_in_the_way_of_a_copy"))]
#[test_case(BELOW_A_FILE_BOOK, None, StatusCode::BAD_REQUEST, None ; "a_copy_below_a_file")]
#[test_case(OUTSIDE_BOOK, None, StatusCode::FORBIDDEN, None ; "a_copy_outside_the_worktree")]
fn a_save_checks_the_file_before_the_engine_reads_the_body(
    path: &str,
    expected_hash: Option<&str>,
    status: StatusCode,
    message: Option<&str>,
) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let xlsx = workbook();
    fs::write(root.join(BOOK), &xlsx).unwrap();
    fs::create_dir(root.join(FOLDER_BOOK)).unwrap();
    #[cfg(unix)]
    {
        symlink(BOOK, root.join(LINKED_BOOK)).unwrap();
        symlink(MISSING_BOOK, root.join(DANGLING_BOOK)).unwrap();
    }
    let unreadable = vec![NOT_ENGINE];

    let reply = match expected_hash {
        Some(expected_hash) => save(&fixture, path, expected_hash, unreadable),
        None => copy(&fixture, path, unreadable),
    };

    assert_eq!(reply.status, status, "{}", reply.body);
    if let Some(message) = message {
        assert!(reply.body.contains(message), "{}", reply.body);
    }
    assert_eq!(fs::read(fixture.root.path().join(BOOK)).unwrap(), xlsx);
}

/// The viewer retries a save answered 503 and takes 409 as a conflict on disk, so a save that
/// meets a busy worktree answers 503, while opening the workbook keeps 409.
#[test]
fn a_save_into_a_busy_worktree_is_one_to_retry() {
    let fixture = Fixture::new();
    let xlsx = workbook();
    fs::write(fixture.root.path().join(BOOK), &xlsx).unwrap();
    let _removal = fixture.removals.claim(fixture.root.path()).unwrap();

    let reply = save(
        &fixture,
        BOOK,
        &hash(&xlsx),
        raised(Book::load(&xlsx).unwrap()),
    );

    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    assert_eq!(
        fixture.get(&format!("sheet?path={BOOK}")).status,
        StatusCode::CONFLICT
    );
    assert_eq!(fs::read(fixture.root.path().join(BOOK)).unwrap(), xlsx);
}

/// A workbook another save or program holds locked is not a conflict, so its save answers 503,
/// which the viewer retries.
#[cfg(unix)]
#[test]
fn a_save_over_a_workbook_another_program_holds_is_one_to_retry() {
    let fixture = Fixture::new();
    let file = fixture.root.path().join(BOOK);
    let xlsx = workbook();
    fs::write(&file, &xlsx).unwrap();
    let held = fs::File::open(&file).unwrap();
    held.lock().unwrap();

    let reply = save(
        &fixture,
        BOOK,
        &hash(&xlsx),
        raised(Book::load(&xlsx).unwrap()),
    );

    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    assert_eq!(fs::read(&file).unwrap(), xlsx);
}

#[test]
fn a_save_over_a_missing_file_makes_none() {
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

#[test_case(COPY_BOOK ; "beside_the_original")]
#[test_case(NESTED_COPY_BOOK ; "in_a_folder_it_makes")]
fn a_copy_makes_a_new_workbook_from_the_engine_encoding(path: &str) {
    let fixture = Fixture::new();
    let xlsx = workbook();
    fs::write(fixture.root.path().join(BOOK), &xlsx).unwrap();

    let reply = copy(&fixture, path, raised(Book::load(&xlsx).unwrap()));

    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    let copied = hash(&fs::read(fixture.root.path().join(path)).unwrap());
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        json!({"hash": copied})
    );
    assert_eq!(reply.headers[SHEET_HASH_HEADER], copied.as_str());
    let book = Book::load(&fs::read(fixture.root.path().join(path)).unwrap()).unwrap();
    assert_eq!(book.shown(0, COST.0, COST.1), RAISED_COST);
    assert_eq!(fs::read(fixture.root.path().join(BOOK)).unwrap(), xlsx);
}

#[test_case(BOOK, StatusCode::CONFLICT ; "over_a_file")]
#[test_case(FOLDER_BOOK, StatusCode::CONFLICT ; "over_a_folder")]
#[test_case(OPENDOCUMENT_BOOK, StatusCode::UNPROCESSABLE_ENTITY ; "as_an_opendocument_spreadsheet")]
#[test_case(OUTSIDE_BOOK, StatusCode::FORBIDDEN ; "outside_the_worktree")]
fn a_refused_copy_writes_nothing(path: &str, status: StatusCode) {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let xlsx = workbook();
    fs::write(root.join(BOOK), &xlsx).unwrap();
    fs::create_dir(root.join(FOLDER_BOOK)).unwrap();

    let reply = copy(&fixture, path, raised(Book::load(&xlsx).unwrap()));

    assert_eq!(reply.status, status, "{}", reply.body);
    assert_eq!(fs::read(root.join(BOOK)).unwrap(), xlsx);
    assert!(root.join(FOLDER_BOOK).is_dir());
    if ![BOOK, FOLDER_BOOK].contains(&path) {
        assert!(!root.join(path).exists());
    }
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
#[test_case(false, false, StatusCode::UNAUTHORIZED ; "without_a_credential")]
#[test_case(true, false, StatusCode::NOT_FOUND ; "with_a_frame_ticket")]
#[test_case(false, true, StatusCode::UNAUTHORIZED ; "a_copy_without_a_credential")]
#[test_case(true, true, StatusCode::NOT_FOUND ; "a_copy_with_a_frame_ticket")]
fn a_save_without_access_to_change_the_worktree_is_refused(
    frame: bool,
    create: bool,
    status: StatusCode,
) {
    let fixture = Fixture::new();
    let xlsx = workbook();
    fs::write(fixture.root.path().join(BOOK), &xlsx).unwrap();
    let query = match create {
        true => sheet_query(&[(PATH_FIELD, COPY_BOOK)]),
        false => save_query(BOOK, &hash(&xlsx)),
    };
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
    assert!(!fixture.root.path().join(COPY_BOOK).exists());
}

fn convert(fixture: &Fixture, body: Vec<u8>, signed_in: bool) -> RawReply {
    convert_at(fixture, &self_path(SHEET_CONVERT_PATH), body, signed_in)
}

fn convert_at(fixture: &Fixture, path: &str, body: Vec<u8>, signed_in: bool) -> RawReply {
    fixture.server.send_raw(
        Some(fixture.server.origin()),
        Method::POST,
        path,
        |request| {
            let request = request.body(body);
            match signed_in {
                true => request.bearer_auth(&fixture.token),
                false => request,
            }
        },
    )
}

/// A viewer's own `.xlsx` bytes, such as a side of a diff, reach the engine as a worktree's
/// workbook does.
#[test]
fn workbook_bytes_convert_without_a_file() {
    let fixture = Fixture::new();
    let xlsx = workbook();

    let reply = convert(&fixture, xlsx.clone(), true);

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[SHEET_HASH_HEADER], hash(&xlsx).as_str());
    assert_eq!(reply.headers[SHEET_READ_ONLY_HEADER], "");
    assert_eq!(reply.headers[CACHE_CONTROL], NO_STORE);
    assert_eq!(reply.headers[SHEET_NUMBERS_HEADER], "0");
    let book = Book::from_bytes(&reply.body).unwrap();
    assert_eq!(book.shown(0, 3, 2), "2400");
}

/// A diff asks for every bit of each number, which follows the encoding in the body.
#[test]
fn a_conversion_that_asks_follows_the_encoding_with_every_bit_of_each_number() {
    let fixture = Fixture::new();
    let path = format!("{}{NUMBERS_QUERY}", self_path(SHEET_CONVERT_PATH));

    let reply = convert_at(&fixture, &path, holding("=0.1+0.2"), true);

    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.headers[SHEET_NUMBERS_HEADER], "1");
    let (encoded, numbers) = reply.body.split_at(reply.body.len() - NUMBER_RECORD_BYTES);
    assert_eq!(Book::from_bytes(encoded).unwrap().shown(0, 1, 1), "0.3");
    let expected: Vec<u8> = [
        0_u32.to_le_bytes(),
        1_i32.to_le_bytes(),
        1_i32.to_le_bytes(),
    ]
    .concat()
    .into_iter()
    .chain((0.1_f64 + 0.2).to_le_bytes())
    .collect();
    assert_eq!(numbers, expected);
}

/// Formulas past what the viewer's engine takes come back as a read-only copy that names them,
/// as a worktree's workbook does.
#[test]
fn workbook_bytes_past_the_viewers_engine_convert_read_only() {
    let fixture = Fixture::new();

    let reply = convert(&fixture, past_the_viewer(), true);

    assert_eq!(reply.status, StatusCode::OK);
    let notice: String = form_urlencoded::parse(reply.headers[SHEET_READ_ONLY_HEADER].as_bytes())
        .map(|(text, _)| text.into_owned())
        .collect();
    assert!(notice.contains(PAST_THE_VIEWER), "{notice}");
}

#[test_case(b"not a workbook".to_vec(), StatusCode::UNPROCESSABLE_ENTITY ; "bytes_that_are_no_workbook")]
#[test_case(too_deep().save().unwrap(), StatusCode::PAYLOAD_TOO_LARGE ; "formulas_past_the_limits")]
fn workbook_bytes_the_engine_cannot_load_are_refused(body: Vec<u8>, status: StatusCode) {
    let fixture = Fixture::new();
    let reply = convert(&fixture, body, true);
    assert_eq!(
        reply.status,
        status,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
}

const ENGINE_INTERNALS: &str = "child exited with signal 9 in /tmp/caudra-engine-7";

#[test]
fn an_engine_that_failed_answers_without_its_internals() {
    let (status, message) = refusal(&SheetError::EngineFailed(ENGINE_INTERNALS.into()));
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(message, WORKBOOK_FAILED);
}

#[test]
fn a_workbook_past_a_bound_answers_why() {
    let error = within_bound(MAX_FILE_BYTES + 1).unwrap_err();
    assert_eq!(
        refusal(&error),
        (StatusCode::PAYLOAD_TOO_LARGE, error.to_string())
    );
}

/// Sends `sent` and then waits forever, declaring `declared` as the body's length, so only a reply
/// that reads no further comes back.
fn convert_unfinished(fixture: &Fixture, sent: Vec<u8>, declared: Option<u64>) -> RawReply {
    let endless =
        stream::once(ready(Ok::<_, Infallible>(Bytes::from(sent)))).chain(stream::pending());
    fixture.server.send_raw(
        Some(fixture.server.origin()),
        Method::POST,
        &self_path(SHEET_CONVERT_PATH),
        |request| {
            let request = request
                .bearer_auth(&fixture.token)
                .timeout(CONVERSION_WAIT * 4)
                .body(Body::wrap_stream(endless));
            match declared {
                Some(size) => request.header(CONTENT_LENGTH, size),
                None => request,
            }
        },
    )
}

fn convert_unread(fixture: &Fixture, declared: u64) -> RawReply {
    convert_unfinished(fixture, b"PK".to_vec(), Some(declared))
}

#[test]
fn bytes_declared_past_the_workbook_bound_are_refused_unread() {
    let fixture = Fixture::new();
    assert_eq!(
        convert_unread(&fixture, MAX_FILE_BYTES + 1).status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[test]
fn undeclared_bytes_past_the_workbook_bound_are_refused_once_read_that_far() {
    let fixture = Fixture::new();
    let past = vec![0; MAX_FILE_BYTES as usize + 1];
    assert_eq!(
        convert_unfinished(&fixture, past, None).status,
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

#[test]
fn bytes_past_the_conversions_at_once_wait_unread_and_are_refused() {
    let fixture = Fixture::new();
    let _held = fixture
        .server
        .block_on(CONVERSIONS.acquire_many(MAX_CONVERSIONS as u32))
        .unwrap();

    let reply = convert_unread(&fixture, MAX_FILE_BYTES);

    assert_eq!(reply.status, StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["error"], CONVERSIONS_BUSY);
}

/// [`workbook`] with the cost raised to [`RAISED_COST`], as `.xlsx` bytes.
fn raised_xlsx() -> Vec<u8> {
    let mut book = Book::load(&workbook()).unwrap();
    book.set(0, COST.0, COST.1, &CellInput::Typed(RAISED_COST.to_owned()))
        .unwrap();
    book.evaluate().unwrap();
    book.save().unwrap()
}

/// The index holds [`workbook`], the working tree `working`.
fn summary_of(fixture: &Fixture, working: &[u8]) -> Reply {
    summary_from(fixture, working, BOOK)
}

/// [`summary_of`], its old side read from `from`.
fn summary_from(fixture: &Fixture, working: &[u8], from: &str) -> Reply {
    let file = fixture.root.path().join(BOOK);
    fs::write(&file, workbook()).unwrap();
    git(fixture.root.path(), &["add", BOOK]);
    fs::write(&file, working).unwrap();
    fixture.get(&format!("git/summary?path={BOOK}&from={from}"))
}

#[test]
fn a_workbook_diff_is_summarized_in_the_engine_as_the_agent_summarizes_it() {
    let fixture = Fixture::new();
    let working = raised_xlsx();

    let reply = summary_of(&fixture, &working);

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let expected = summarize(MediaKind::Workbook, Some(&workbook()), Some(&working)).unwrap();
    assert!(expected.text.contains(RAISED_TOTAL), "{}", expected.text);
    assert_eq!(
        serde_json::from_str::<Value>(&reply.body).unwrap(),
        serde_json::to_value(expected).unwrap()
    );
    assert_eq!(CONVERSIONS.available_permits(), MAX_CONVERSIONS);
}

#[test]
fn a_workbook_summary_past_the_engines_limits_is_refused() {
    let fixture = Fixture::new();

    let reply = summary_of(&fixture, &too_deep().save().unwrap());

    assert_eq!(
        reply.status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        reply.body
    );
}

/// A side outside the worktree would be refused by its read, so a busy answer for it means no
/// side was read.
#[test_case(BOOK ; "both_sides")]
#[test_case(OUTSIDE_BOOK ; "before_either_side_is_read")]
fn a_workbook_summary_past_the_conversions_at_once_is_refused(from: &str) {
    let fixture = Fixture::new();
    let _held = fixture
        .server
        .block_on(CONVERSIONS.acquire_many(MAX_CONVERSIONS as u32))
        .unwrap();

    let reply = summary_from(&fixture, &raised_xlsx(), from);

    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(body["error"], CONVERSIONS_BUSY);
}

#[test]
fn an_admitted_body_that_stops_arriving_is_refused_and_frees_its_slot() {
    let fixture = Fixture::new();

    let reply = convert_unread(&fixture, MAX_FILE_BYTES);

    assert_eq!(reply.status, StatusCode::REQUEST_TIMEOUT);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["error"], BODY_TOO_SLOW);
    assert_eq!(CONVERSIONS.available_permits(), MAX_CONVERSIONS);
}

#[test]
fn a_conversion_keeps_its_slot_until_the_engine_is_done_with_the_body() {
    let fixture = Fixture::new();
    let (finish, finished) = mpsc::channel::<()>();
    fixture.server.block_on(async {
        let permit = CONVERSIONS.acquire().await.unwrap();
        drop(blocking_with(permit, move || finished.recv()));
    });

    assert_eq!(CONVERSIONS.available_permits(), MAX_CONVERSIONS - 1);
    finish.send(()).unwrap();
    let freed = fixture.server.block_on(async {
        timeout(
            CONVERSION_WAIT,
            CONVERSIONS.acquire_many(MAX_CONVERSIONS as u32),
        )
        .await
    });
    assert!(freed.is_ok_and(|permits| permits.is_ok()));
}

#[test]
fn workbook_bytes_convert_only_for_a_signed_in_page() {
    let fixture = Fixture::new();
    assert_eq!(
        convert(&fixture, workbook(), false).status,
        StatusCode::UNAUTHORIZED
    );
}
