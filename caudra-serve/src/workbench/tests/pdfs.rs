use std::collections::BTreeMap;
use std::convert::Infallible;
use std::fs;
use std::future::ready;
use std::time::Duration;

use axum::body::Bytes;

use caudra_pdf::{Diff, DiffBox, PageDiff, PagePair, TextChange};
use caudra_typst::{Format, Now, OutputOptions, PackageDirs, Request};
use futures_util::{StreamExt, stream};
use http::header::CONTENT_LENGTH;
use http::{Method, StatusCode};
use reqwest::Body;
use serde_json::Value;
use tempfile::TempDir;
use test_case::test_case;

use super::Fixture;
use crate::test_server::{RawReply, self_path};
use crate::workbench::PDF_DIFF_PATH;
use crate::workbench::pdfs::{
    MAX_CHANGE_CHARS, MAX_SIDE_BYTES, MAX_TEXT_BYTES, NEW_NOT_PDF, NOT_COMPARED, OLD_NOT_PDF,
    OLD_PAST_BODY, bounded,
};

const MAIN: &str = "main.typ";
const LAYOUT: &str = "#set page(paper: \"a5\", margin: 2cm)\n";
const PAGE_BREAK: &str = "\n#pagebreak()\n";
const PAGE_ONE: &str =
    "Apples grow on trees in the orchard behind the old farmhouse near the river.";
const PAGE_TWO: &str =
    "Bridges span the wide valley where the morning trains cross toward the city.";
const PAGE_THREE: &str =
    "Copper wires carry the signal from the station to every house on the hill.";
const INSERTED: &str =
    "Dolphins swim beside the boats that leave the harbour before the sun rises.";
const CHANGED_THREE: &str =
    "Copper wires carry the signal from the station to every barn on the hill.";
/// An A5 page in points, as Typst sets it.
const A5: (f64, f64) = (419.53, 595.28);
const POINT_TOLERANCE: f64 = 0.5;
const ERROR_FIELD: &str = "error";
const NOT_A_PDF: &[u8] = b"PK\x03\x04 a workbook, not a PDF";
const SHORTENED: char = '…';
const PDF_START: &[u8] = b"%PDF-";
/// Long enough for a reply the server sends before it reads the body, which never ends.
const UNREAD_TIMEOUT: Duration = Duration::from_secs(20);

/// The PDF Typst makes of `texts`, one A5 page each.
fn pages(texts: &[&str]) -> Vec<u8> {
    let directory = TempDir::new().unwrap();
    fs::write(
        directory.path().join(MAIN),
        format!("{LAYOUT}{}", texts.join(PAGE_BREAK)),
    )
    .unwrap();
    let request = Request {
        root: directory.path().to_owned(),
        main: MAIN.to_owned(),
        inputs: BTreeMap::new(),
        now: Now::current(),
        output: OutputOptions {
            format: Format::Pdf,
            ..OutputOptions::default()
        },
        packages: PackageDirs {
            cache: directory.path().join("cache"),
            data: None,
        },
        system_fonts: false,
    };
    let mut compiled = caudra_typst::compile(&request).unwrap();
    assert!(compiled.succeeded(), "{:?}", compiled.diagnostics);
    compiled.output.remove(0)
}

fn compare(fixture: &Fixture, old: &[u8], new: &[u8], signed_in: bool) -> RawReply {
    compare_split(fixture, old.len(), [old, new].concat(), signed_in)
}

fn compare_split(fixture: &Fixture, old_bytes: usize, body: Vec<u8>, signed_in: bool) -> RawReply {
    fixture.server.send_raw(
        Some(fixture.server.origin()),
        Method::POST,
        &format!("{}?old_bytes={old_bytes}", self_path(PDF_DIFF_PATH)),
        |request| {
            let request = request.body(body);
            match signed_in {
                true => request.bearer_auth(&fixture.token),
                false => request,
            }
        },
    )
}

fn error_of(reply: &RawReply) -> String {
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    body[ERROR_FIELD].as_str().unwrap().to_owned()
}

fn near(actual: f64, expected: f64) -> bool {
    (actual - expected).abs() < POINT_TOLERANCE
}

/// A page inserted before a changed one pairs the pages around it by their text, shows as a page
/// on the new side only, boxed whole, and leaves the changed page's boxes on the page.
#[test]
fn an_inserted_page_aligns_and_the_changes_are_boxed_in_points() {
    let fixture = Fixture::new();
    let before = pages(&[PAGE_ONE, PAGE_TWO, PAGE_THREE]);
    let after = pages(&[PAGE_ONE, INSERTED, PAGE_TWO, CHANGED_THREE]);

    let reply = compare(&fixture, &before, &after, true);

    assert_eq!(
        reply.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    let diff: Diff = serde_json::from_slice(&reply.body).unwrap();
    let pair = |a, b| PagePair { a, b };
    assert_eq!(
        diff.alignment,
        [
            pair(Some(1), Some(1)),
            pair(None, Some(2)),
            pair(Some(2), Some(3)),
            pair(Some(3), Some(4)),
        ]
    );
    let [inserted, changed] = diff.pages.as_slice() else {
        panic!("{:?}", diff.pages);
    };
    assert_eq!((inserted.a, inserted.b), (None, Some(2)));
    let [whole] = inserted.boxes.as_slice() else {
        panic!("{:?}", inserted.boxes);
    };
    assert!(
        whole.x == 0.0 && whole.y == 0.0 && near(whole.w, A5.0) && near(whole.h, A5.1),
        "{whole:?}"
    );
    assert_eq!((changed.a, changed.b), (Some(3), Some(4)));
    assert_eq!(
        changed.text_changes,
        [TextChange {
            removed: "house".to_owned(),
            added: "barn".to_owned(),
        }]
    );
    assert!(!changed.boxes.is_empty());
    for area in &changed.boxes {
        assert!(
            area.x >= 0.0
                && area.y >= 0.0
                && area.x + area.w <= A5.0 + POINT_TOLERANCE
                && area.y + area.h <= A5.1 + POINT_TOLERANCE,
            "{area:?}"
        );
    }
    assert!(
        changed.changed_ratio > 0.0 && changed.changed_ratio < 0.2,
        "{changed:?}"
    );
}

#[test]
fn pdfs_compare_only_for_a_signed_in_page() {
    let fixture = Fixture::new();
    let pdf = pages(&[PAGE_ONE]);
    assert_eq!(
        compare(&fixture, &pdf, &pdf, false).status,
        StatusCode::UNAUTHORIZED
    );
}

#[test_case(true, OLD_NOT_PDF ; "old_side")]
#[test_case(false, NEW_NOT_PDF ; "new_side")]
fn a_side_that_is_not_a_pdf_is_refused_by_name(old_is_junk: bool, refusal: &str) {
    let fixture = Fixture::new();
    let pdf = pages(&[PAGE_ONE]);
    let (old, new) = match old_is_junk {
        true => (NOT_A_PDF, pdf.as_slice()),
        false => (pdf.as_slice(), NOT_A_PDF),
    };

    let reply = compare(&fixture, old, new, true);

    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(error_of(&reply), refusal);
}

#[test]
fn a_damaged_pdf_says_why_it_was_not_compared() {
    let fixture = Fixture::new();
    let pdf = pages(&[PAGE_ONE]);
    let damaged = &pdf[..pdf.len() / 2];

    let reply = compare(&fixture, &pdf, damaged, true);

    assert_eq!(reply.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        error_of(&reply).starts_with(NOT_COMPARED),
        "{}",
        error_of(&reply)
    );
}

#[test]
fn an_old_side_longer_than_the_body_is_refused() {
    let fixture = Fixture::new();
    let pdf = pages(&[PAGE_ONE]);

    let reply = compare_split(&fixture, pdf.len() + 1, pdf, true);

    assert_eq!(reply.status, StatusCode::BAD_REQUEST);
    assert_eq!(error_of(&reply), OLD_PAST_BODY);
}

#[test_case(MAX_SIDE_BYTES + 1, 0 ; "old_side")]
#[test_case(0, 2 * MAX_SIDE_BYTES + 1 ; "body")]
fn a_side_past_the_bound_is_refused_unread(old_bytes: u64, declared: u64) {
    let fixture = Fixture::new();
    let endless = stream::once(ready(Ok::<_, Infallible>(Bytes::from_static(PDF_START))))
        .chain(stream::pending());
    let reply = fixture.server.send_raw(
        Some(fixture.server.origin()),
        Method::POST,
        &format!("{}?old_bytes={old_bytes}", self_path(PDF_DIFF_PATH)),
        |request| {
            request
                .bearer_auth(&fixture.token)
                .timeout(UNREAD_TIMEOUT)
                .header(CONTENT_LENGTH, declared)
                .body(Body::wrap_stream(endless))
        },
    );
    assert_eq!(reply.status, StatusCode::PAYLOAD_TOO_LARGE);
}

fn changed_page(changes: usize, text: &str) -> PageDiff {
    PageDiff {
        a: Some(1),
        b: Some(1),
        text_changes: vec![
            TextChange {
                removed: text.to_owned(),
                added: String::new(),
            };
            changes
        ],
        omitted_text_changes: 0,
        boxes: vec![DiffBox {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        }],
        changed_ratio: 0.1,
    }
}

/// Text changes keep in page order while they fit, and the rest count as omitted.
#[test]
fn text_changes_past_the_reply_s_room_count_as_omitted() {
    let word = "a".repeat(MAX_CHANGE_CHARS);
    let fit = MAX_TEXT_BYTES / word.len();
    let first = fit / 2;
    let diff = Diff {
        alignment: Vec::new(),
        pages: vec![
            changed_page(first, &word),
            changed_page(fit, &word),
            changed_page(1, "b"),
        ],
        changed_ratio: 0.1,
    };

    let kept = bounded(diff);

    let counts: Vec<_> = kept
        .pages
        .iter()
        .map(|page| (page.text_changes.len(), page.omitted_text_changes))
        .collect();
    assert_eq!(counts, [(first, 0), (fit - first, first), (0, 1)]);
}

#[test]
fn a_long_text_change_is_cut_short() {
    let long = "a".repeat(MAX_CHANGE_CHARS + 1);
    let diff = Diff {
        alignment: Vec::new(),
        pages: vec![changed_page(1, &long)],
        changed_ratio: 0.1,
    };

    let kept = bounded(diff);

    let removed = &kept.pages[0].text_changes[0].removed;
    assert_eq!(removed.chars().count(), MAX_CHANGE_CHARS + 1);
    assert!(removed.ends_with(SHORTENED));
}
