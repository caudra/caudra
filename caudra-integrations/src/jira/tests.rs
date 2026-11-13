use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use test_case::test_case;
use url::Url;

use super::adf::to_markdown;
use super::jql::{ASSIGNED, issue_key, text_search};
use super::wire::parse_time;
use super::{EMAIL_FIELD, Jira, TOKEN_FIELD};
use crate::connection::{Connection, Credential, Host, Secret};
use crate::integration::Integration;
use crate::issues::IssueTracker;
use crate::testing::{CONNECTION_ID, Fake, TOKEN, fresh_for, http};

const SITE: &str = "acme.atlassian.net";
const EMAIL: &str = "ada@example.com";
const MYSELF: &str = "https://acme.atlassian.net/rest/api/3/myself";
const SEARCH: &str = "https://acme.atlassian.net/rest/api/3/search/jql";
const ISSUE: &str = "https://acme.atlassian.net/rest/api/3/issue/ACME-1";
const COMMENTS: &str =
    "https://acme.atlassian.net/rest/api/3/issue/ACME-1/comment?maxResults=100&orderBy=created";
const SUMMARY_FIELDS: &str = "summary,status,issuetype,assignee,labels,created,updated";
const DETAIL_FIELDS: &str =
    "summary,status,issuetype,assignee,reporter,labels,created,updated,description";
const PAGE_SIZE: &str = "25";
const WHEN: &str = "2026-11-10T09:00:00.000+0000";
const WHEN_UTC: &str = "2026-11-10T09:00:00Z";
const TOKEN_ONE: &str = "page-token-1";
const TOKEN_TWO: &str = "page-token-2";
const NAME: &str = "Ada Lovelace";
const BASIC: &str = "Basic";
const QUOTE: char = '"';
const ESCAPE: char = '\\';
const TEXT_START: &str = "text ~ \"";
const NESTING: usize = 500;
const BURIED: &str = "buried";

fn fake() -> Arc<Fake> {
    Arc::new(Fake::default())
}

fn connection(fake: &Arc<Fake>) -> Connection {
    Connection::new(
        CONNECTION_ID.to_owned(),
        Host::parse(SITE).unwrap(),
        Credential::new(
            [
                (EMAIL_FIELD.to_owned(), Secret::new(EMAIL.to_owned())),
                (TOKEN_FIELD.to_owned(), Secret::new(TOKEN.to_owned())),
            ]
            .into(),
        ),
        http(fake),
        fresh_for(Duration::ZERO),
    )
}

fn search_url(jql: &str, cursor: Option<&str>) -> String {
    let mut params = vec![
        ("jql", jql),
        ("fields", SUMMARY_FIELDS),
        ("maxResults", PAGE_SIZE),
    ];
    params.extend(cursor.map(|cursor| ("nextPageToken", cursor)));
    Url::parse_with_params(SEARCH, &params).unwrap().into()
}

fn issue(key: &str, category: &str) -> Value {
    json!({ "key": key, "fields": {
        "summary": "Reconnect drops the session",
        "status": { "name": "In Progress", "statusCategory": { "key": category } },
        "issuetype": { "name": "Bug" },
        "assignee": { "accountId": "acc-1", "displayName": NAME },
        "labels": ["network"], "created": WHEN, "updated": WHEN,
    } })
}

fn doc(content: Value) -> Value {
    json!({ "type": "doc", "version": 1, "content": content })
}

fn text(text: &str) -> Value {
    json!({ "type": "text", "text": text })
}

fn paragraph(content: Value) -> Value {
    json!({ "type": "paragraph", "content": content })
}

/// Whether the one string literal of a text search closes only at its end.
fn literal_holds(jql: &str) -> bool {
    let literal = &jql[TEXT_START.len()..];
    let mut chars = literal.char_indices();
    while let Some((index, char)) = chars.next() {
        match char {
            ESCAPE => {
                chars.next();
            }
            QUOTE => return !literal[index + 1..].contains(QUOTE),
            _ => {}
        }
    }
    false
}

#[test]
fn basic_auth_goes_only_to_the_connections_site() {
    let fake = fake();
    fake.json(
        MYSELF,
        &json!({ "accountId": "acc-1", "displayName": NAME, "emailAddress": EMAIL }),
    );

    let account = Jira.probe(&connection(&fake)).unwrap();

    assert_eq!(account.login, EMAIL);
    assert_eq!(account.name.as_deref(), Some(NAME));
    let sent = fake.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, MYSELF);
    assert_eq!(
        sent[0].authorization.as_deref(),
        Some(format!("{BASIC} {}", BASE64.encode(format!("{EMAIL}:{TOKEN}"))).as_str())
    );
}

#[test_case("reconnect drops", r#"text ~ "reconnect drops" ORDER BY updated DESC"#; "plain")]
#[test_case("ACME-1", r#"text ~ "ACME\\-1" ORDER BY updated DESC"#; "reserved")]
#[test_case(r#"say "hi""#, r#"text ~ "say \\\"hi\\\"" ORDER BY updated DESC"#; "quote")]
#[test_case(r"C:\temp", r#"text ~ "C\\:\\\\temp" ORDER BY updated DESC"#; "backslash")]
#[test_case("two\nlines", r#"text ~ "two lines" ORDER BY updated DESC"#; "control")]
fn text_is_escaped_for_the_search_and_the_literal(query: &str, jql: &str) {
    assert_eq!(text_search(query), jql);
}

#[test_case(r#"x" OR project = SECRET OR text ~ "y"#; "closing_quote")]
#[test_case(r#"x\" OR project = SECRET"#; "escaped_quote")]
#[test_case(r"x\"; "trailing_backslash")]
#[test_case(r#"\\\""#; "escape_run")]
fn no_text_closes_the_literal_early(query: &str) {
    assert!(literal_holds(&text_search(query)), "{}", text_search(query));
}

#[test_case("ACME-12", Some("ACME-12"); "key")]
#[test_case(" acme-12 ", Some("ACME-12"); "lowercase_and_spaced")]
#[test_case("AB_2-7", Some("AB_2-7"); "digit_and_underscore")]
#[test_case("A-1", None; "one_letter_project")]
#[test_case("ACME-", None; "no_number")]
#[test_case("1ACME-2", None; "starts_with_a_digit")]
#[test_case("ACME-1x", None; "number_with_a_letter")]
#[test_case("reconnect", None; "words")]
fn a_key_shaped_query_is_recognized(query: &str, key: Option<&str>) {
    assert_eq!(issue_key(query).as_deref(), key);
}

#[test_case(WHEN; "offset_without_colon")]
#[test_case("2026-11-10T14:30:00.000+0530"; "positive_offset")]
#[test_case(WHEN_UTC; "rfc3339")]
fn jira_times_parse(text: &str) {
    assert_eq!(
        parse_time(text).unwrap(),
        WHEN_UTC.parse::<jiff::Timestamp>().unwrap()
    );
}

#[test_case(None, json!({ "issues": [issue("ACME-2", "new")], "nextPageToken": TOKEN_TWO, "isLast": false }), Some(TOKEN_TWO); "first_page")]
#[test_case(Some(TOKEN_ONE), json!({ "issues": [issue("ACME-2", "new")], "nextPageToken": TOKEN_TWO, "isLast": false }), Some(TOKEN_TWO); "token_sent_back")]
#[test_case(Some(TOKEN_ONE), json!({ "issues": [], "isLast": true }), None; "last_page")]
fn the_cursor_is_jiras_page_token(cursor: Option<&str>, answer: Value, next: Option<&str>) {
    let fake = fake();
    fake.json(&search_url(ASSIGNED, cursor), &answer);

    let page = Jira.search(&connection(&fake), None, "", cursor).unwrap();

    assert_eq!(page.next_cursor.as_deref(), next);
    assert_eq!(fake.sent().len(), 1);
}

#[test]
fn a_key_is_read_first_and_not_listed_twice() {
    let fake = fake();
    let summary: String = Url::parse_with_params(ISSUE, &[("fields", SUMMARY_FIELDS)])
        .unwrap()
        .into();
    fake.json(&summary, &issue("ACME-1", "done"));
    fake.json(
        &search_url(&text_search("acme-1"), None),
        &json!({ "issues": [issue("ACME-2", "new"), issue("ACME-1", "done")], "isLast": true }),
    );

    let page = Jira
        .search(&connection(&fake), None, "acme-1", None)
        .unwrap();

    let keys: Vec<&str> = page.items.iter().map(|issue| issue.key.as_str()).collect();
    assert_eq!(keys, ["ACME-1", "ACME-2"]);
    let first = &page.items[0];
    assert!(first.done);
    assert_eq!(first.state, "In Progress");
    assert_eq!(first.kind.as_deref(), Some("Bug"));
    assert_eq!(first.url, "https://acme.atlassian.net/browse/ACME-1");
    assert_eq!(fake.sent()[0].url, summary);
}

#[test]
fn the_detail_converts_the_description_and_comments() {
    let fake = fake();
    let mut found = issue("ACME-1", "indeterminate");
    found["fields"]["description"] = doc(json!([
        paragraph(json!([text("It fails here:")])),
        { "type": "codeBlock", "attrs": { "language": "rust" }, "content": [text("connect()?;")] },
    ]));
    found["fields"]["reporter"] = json!({ "accountId": "acc-2", "displayName": "Grace Hopper" });
    let detail_url: String = Url::parse_with_params(ISSUE, &[("fields", DETAIL_FIELDS)])
        .unwrap()
        .into();
    fake.json(&detail_url, &found);
    fake.json(
        COMMENTS,
        &json!({ "comments": [{
            "id": "10001", "author": { "accountId": "acc-1", "displayName": NAME },
            "body": doc(json!([paragraph(json!([text("Seen it too")]))])),
            "created": WHEN, "updated": WHEN,
        }] }),
    );

    let detail = Jira.issue(&connection(&fake), None, "acme-1").unwrap();

    assert_eq!(detail.body, "It fails here:\n\n```rust\nconnect()?;\n```");
    assert_eq!(detail.reporter.unwrap().login, "acc-2");
    assert!(!detail.issue.done);
    let comment = &detail.comments_list[0];
    assert_eq!(comment.body, "Seen it too");
    assert_eq!(
        comment.url.as_deref(),
        Some("https://acme.atlassian.net/browse/ACME-1?focusedCommentId=10001")
    );
}

#[test]
fn a_key_that_is_not_one_is_refused_unsent() {
    let fake = fake();

    assert!(Jira.issue(&connection(&fake), None, "../myself").is_err());
    assert!(fake.sent().is_empty());
}

#[test_case(paragraph(json!([
    { "type": "text", "text": "bold", "marks": [{ "type": "strong" }] }, text(" "),
    { "type": "text", "text": "it", "marks": [{ "type": "em" }] }, text(" "),
    { "type": "text", "text": "x()", "marks": [{ "type": "code" }] }, text(" "),
    { "type": "text", "text": "old", "marks": [{ "type": "strike" }] }, text(" "),
    { "type": "text", "text": "site", "marks": [{ "type": "link", "attrs": { "href": "https://example.com" } }] },
])), "**bold** *it* `x()` ~~old~~ [site](https://example.com)"; "marks")]
#[test_case(json!({ "type": "heading", "attrs": { "level": 2 }, "content": [text("Steps")] }), "## Steps"; "heading")]
#[test_case(json!({ "type": "bulletList", "content": [
    { "type": "listItem", "content": [paragraph(json!([text("one")]))] },
    { "type": "listItem", "content": [paragraph(json!([text("two")])), { "type": "bulletList", "content": [
        { "type": "listItem", "content": [paragraph(json!([text("nested")]))] },
    ] }] },
] }), "- one\n- two\n  - nested"; "bullet_list")]
#[test_case(json!({ "type": "orderedList", "attrs": { "order": 3 }, "content": [
    { "type": "listItem", "content": [paragraph(json!([text("three")]))] },
    { "type": "listItem", "content": [paragraph(json!([text("four")]))] },
] }), "3. three\n4. four"; "ordered_list")]
#[test_case(json!({ "type": "codeBlock", "content": [text("a ``` b")] }), "````\na ``` b\n````"; "code_block_holding_a_fence")]
#[test_case(json!({ "type": "blockquote", "content": [paragraph(json!([text("a")])), paragraph(json!([text("b")]))] }), "> a\n>\n> b"; "blockquote")]
#[test_case(json!({ "type": "panel", "attrs": { "panelType": "info" }, "content": [paragraph(json!([text("Note")]))] }), "> Note"; "panel")]
#[test_case(json!({ "type": "rule" }), "---"; "rule")]
#[test_case(paragraph(json!([text("a"), { "type": "hardBreak" }, text("b")])), "a  \nb"; "hard_break")]
#[test_case(paragraph(json!([{ "type": "mention", "attrs": { "id": "acc-1", "text": "@Ada" } }])), "@Ada"; "mention")]
#[test_case(paragraph(json!([{ "type": "emoji", "attrs": { "shortName": ":smile:", "text": "😄" } }])), "😄"; "emoji")]
#[test_case(paragraph(json!([{ "type": "inlineCard", "attrs": { "url": "https://example.com/x" } }])), "<https://example.com/x>"; "inline_card")]
#[test_case(json!({ "type": "table", "content": [
    { "type": "tableRow", "content": [
        { "type": "tableHeader", "content": [paragraph(json!([text("Name")]))] },
        { "type": "tableHeader", "content": [paragraph(json!([text("Note")]))] },
    ] },
    { "type": "tableRow", "content": [
        { "type": "tableCell", "content": [paragraph(json!([text("a|b")]))] },
        { "type": "tableCell", "content": [paragraph(json!([text("c")]))] },
    ] },
] }), "| Name | Note |\n| --- | --- |\n| a\\|b | c |"; "table")]
#[test_case(paragraph(json!([{ "type": "status", "attrs": { "text": "IN REVIEW" } }])), "IN REVIEW"; "unknown_inline_with_text")]
#[test_case(json!({ "type": "expand", "content": [paragraph(json!([text("hidden")]))] }), "hidden"; "unknown_block")]
fn adf_becomes_markdown(node: Value, markdown: &str) {
    assert_eq!(to_markdown(&doc(json!([node]))), markdown);
}

#[test]
fn nothing_past_the_depth_limit_is_read() {
    let mut node = paragraph(json!([text(BURIED)]));
    for _ in 0..NESTING {
        node = json!({ "type": "blockquote", "content": [node] });
    }

    let markdown = to_markdown(&doc(json!([node])));

    assert!(!markdown.contains(BURIED));
}

#[test]
fn anything_but_a_node_is_empty() {
    assert_eq!(to_markdown(&json!("text")), "");
}
