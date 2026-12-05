use std::fs;

use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{Fixture, git};
use crate::browser::{CROSS_ORIGIN_RESOURCE_POLICY, RESOURCE_CSP};
use crate::routes::NO_SNIFF;
use crate::test_server::RawReply;

const PATH: &str = "hello page.HTML";
const ENCODED: &str = "hello%20page.HTML";
const DOC: &str = "<!doctype html><p>original";
const DRAFT: &str = "draft";
const PAGES: &str = "pages";
const TRUST: &str = "remote-content";

fn open(f: &Fixture) -> Value {
    f.ok(PAGES, json!({"path":PATH,"remote":"default"}))
}

fn get(f: &Fixture, url: &str) -> RawReply {
    f.server.send_raw(None, Method::GET, url, |r| r)
}

#[test_case(false; "working")]
#[test_case(true; "revision")]
fn page_reads_subresources_from_same_base(revision: bool) {
    let f = Fixture::new();
    const CSS: &str = "base.css";
    const WORKING: &str = "working";
    const COMMITTED: &str = "committed";
    fs::write(f.root.path().join(PATH), DOC).unwrap();
    fs::write(f.root.path().join(CSS), COMMITTED).unwrap();
    git(f.root.path(), &["add", PATH, CSS]);
    git(f.root.path(), &["commit", "-m", COMMITTED]);
    fs::write(f.root.path().join(CSS), WORKING).unwrap();
    let mut ask = json!({"path":PATH,"draft":DRAFT,"remote":"once"});
    if revision {
        ask["revision"] = json!({"target":"commit","revision":f.head(),"side":"new"});
    }
    let page = f.ok(PAGES, ask);
    assert_eq!(page["remote"], json!({"allowed":true,"remembered":false}));
    let url = page["url"].as_str().unwrap();
    assert!(url.ends_with(ENCODED));
    let doc = get(&f, url);
    assert_eq!(doc.status, StatusCode::OK);
    assert_eq!(doc.headers[CONTENT_TYPE], "text/html; charset=utf-8");
    assert!(doc.body.ends_with(DRAFT.as_bytes()));
    let css = get(&f, &url.replace(ENCODED, CSS));
    assert_eq!(css.status, StatusCode::OK);
    assert_eq!(
        css.body,
        if revision { COMMITTED } else { WORKING }.as_bytes()
    );
}

#[test]
fn page_scope_and_sign_out() {
    let f = Fixture::new();
    fs::write(f.root.path().join(PATH), DOC).unwrap();
    let page = open(&f);
    let cap = page["capability"].as_str().unwrap();
    let url = page["url"].as_str().unwrap();
    for wrong in [
        url.replace(&f.id, "other"),
        url.replace(cap, "unknown"),
        url.replace("/_/", "/other/"),
        url.replace(ENCODED, "assets/.hidden"),
    ] {
        let reply = get(&f, &wrong);
        assert_eq!(reply.status, StatusCode::NOT_FOUND);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
    }
    assert_eq!(get(&f, url).status, StatusCode::OK);
    let other = f.server.device_token();
    let put = |token| {
        f.server
            .send(Method::PUT, &f.url(&format!("pages/{cap}/draft")), |r| {
                r.bearer_auth(token).body(DRAFT)
            })
    };
    assert_eq!(put(&other).status, StatusCode::NOT_FOUND);
    assert_eq!(put(&f.token).status, StatusCode::NO_CONTENT);
    assert!(get(&f, url).body.ends_with(DRAFT.as_bytes()));
    f.server.sign_out(&f.server.device_id(&f.token));
    assert_eq!(get(&f, url).status, StatusCode::NOT_FOUND);
}

#[test]
fn page_resource_headers_and_charset() {
    let f = Fixture::new();
    fs::write(f.root.path().join(PATH), [0xff]).unwrap();
    let page = open(&f);
    let url = page["url"].as_str().unwrap();
    let doc = get(&f, url);
    assert_eq!(doc.headers[CONTENT_TYPE], "text/html");
    assert_eq!(doc.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
    for (name, kind, cors) in [
        ("type.WOFF2", "font/woff2", true),
        ("data.unknown", "application/octet-stream", false),
        ("code.mjs", "text/javascript", false),
        ("data.SVG", "image/svg+xml", false),
    ] {
        fs::write(f.root.path().join(name), DOC).unwrap();
        let reply = get(&f, &url.replace(ENCODED, name));
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers[CONTENT_TYPE], kind);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], RESOURCE_CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        assert_eq!(reply.headers[CROSS_ORIGIN_RESOURCE_POLICY], "cross-origin");
        assert_eq!(
            reply
                .headers
                .get(ACCESS_CONTROL_ALLOW_ORIGIN)
                .map(|v| v.to_str().unwrap()),
            cors.then_some("*")
        );
    }
}

#[test]
fn page_trust_and_deletion() {
    let f = Fixture::new();
    let file = json!({"path":PATH});
    for (method, allowed) in [(Method::PUT, true), (Method::DELETE, false)] {
        let change = f.server.send(method, &f.url(TRUST), |r| {
            r.bearer_auth(&f.token).json(&file)
        });
        assert_eq!(change.status, StatusCode::NO_CONTENT);
        assert_eq!(
            f.json(&format!("{TRUST}?path={ENCODED}")),
            json!({"remembered":allowed})
        );
        let page = open(&f);
        assert_eq!(
            page["remote"],
            json!({"allowed":allowed,"remembered":allowed})
        );
        let cap = page["capability"].as_str().unwrap();
        for _ in 0..2 {
            let removed = f
                .server
                .send(Method::DELETE, &f.url(&format!("pages/{cap}")), |r| {
                    r.bearer_auth(&f.token)
                });
            assert_eq!(removed.status, StatusCode::NO_CONTENT);
        }
        assert_eq!(
            get(&f, page["url"].as_str().unwrap()).status,
            StatusCode::NOT_FOUND
        );
    }
}
