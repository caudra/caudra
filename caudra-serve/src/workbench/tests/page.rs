use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;

use http::header::{
    ACCESS_CONTROL_ALLOW_ORIGIN, CONTENT_SECURITY_POLICY, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{Fixture, git};
use crate::browser::{ANY_ORIGIN, CROSS_ORIGIN, CROSS_ORIGIN_RESOURCE_POLICY, RESOURCE_CSP};
use crate::routes::NO_SNIFF;
use crate::test_server::RawReply;

const PATH: &str = "hello page.HTML";
const ENCODED: &str = "hello%20page.HTML";
const DOC: &str = "<!doctype html><p>original";
const DRAFT: &str = "draft";
const PAGES: &str = "pages";
const TRUST: &str = "remote-content";
const SIBLING: &str = "sibling.html";
const REMOTE_SOURCE: &str = " https:";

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
    let keep = |token| {
        f.server
            .send(Method::POST, &f.url(&format!("pages/{cap}/keep")), |r| {
                r.bearer_auth(token)
            })
            .status
    };
    assert_eq!(keep(&other), StatusCode::NOT_FOUND);
    assert_eq!(keep(&f.token), StatusCode::NO_CONTENT);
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
    assert_eq!(doc.headers[ACCESS_CONTROL_ALLOW_ORIGIN], ANY_ORIGIN);
    for (name, kind) in [
        ("type.WOFF2", Some("font/woff2")),
        ("code.mjs", Some("text/javascript")),
        ("data.SVG", Some("image/svg+xml")),
        ("data.json", None),
        ("module.wasm", None),
        ("data.unknown", None),
    ] {
        fs::write(f.root.path().join(name), DOC).unwrap();
        let reply = get(&f, &url.replace(ENCODED, name));
        let Some(kind) = kind else {
            assert_eq!(reply.status, StatusCode::NOT_FOUND, "{name}");
            continue;
        };
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers[CONTENT_TYPE], kind);
        assert_eq!(reply.headers[CONTENT_SECURITY_POLICY], RESOURCE_CSP);
        assert_eq!(reply.headers[X_CONTENT_TYPE_OPTIONS], NO_SNIFF);
        assert_eq!(reply.headers[CROSS_ORIGIN_RESOURCE_POLICY], CROSS_ORIGIN);
        assert_eq!(reply.headers[ACCESS_CONTROL_ALLOW_ORIGIN], ANY_ORIGIN);
    }
}

#[cfg(unix)]
#[test_case("cfg.js", ".env", "cfg.js", StatusCode::NOT_FOUND; "link_to_dot_file")]
#[test_case("cfg.js", ".hidden/app.js", "cfg.js", StatusCode::NOT_FOUND; "link_into_dot_directory")]
#[test_case("assets", ".hidden", "assets/app.js", StatusCode::NOT_FOUND; "linked_dot_directory")]
#[test_case("cfg.js", "secret", "cfg.js", StatusCode::NOT_FOUND; "link_to_unserved_type")]
#[test_case("cfg.js", "lib/app.js", "cfg.js", StatusCode::OK; "link_to_served_file")]
fn page_judges_where_links_lead(link: &str, target: &str, request: &str, expected: StatusCode) {
    let f = Fixture::new();
    let root = f.root.path();
    fs::write(root.join(PATH), DOC).unwrap();
    for directory in [".hidden", "lib"] {
        fs::create_dir(root.join(directory)).unwrap();
    }
    for file in [".env", ".hidden/app.js", "secret", "lib/app.js"] {
        fs::write(root.join(file), DOC).unwrap();
    }
    symlink(root.join(target), root.join(link)).unwrap();
    let url = open(&f)["url"].as_str().unwrap().replace(ENCODED, request);
    assert_eq!(get(&f, &url).status, expected);
}

#[test]
fn page_allows_remote_content_per_document() {
    let f = Fixture::new();
    for name in [PATH, SIBLING] {
        fs::write(f.root.path().join(name), DOC).unwrap();
    }
    let page = f.ok(PAGES, json!({"path":PATH,"remote":"once"}));
    let url = page["url"].as_str().unwrap();
    let remote = |name: &str| {
        let reply = get(&f, &url.replace(ENCODED, name));
        assert_eq!(reply.status, StatusCode::OK);
        reply.headers[CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains(REMOTE_SOURCE)
    };
    assert!(remote(ENCODED));
    assert!(!remote(SIBLING));
    let trusted = f.server.send(Method::PUT, &f.url(TRUST), |r| {
        r.bearer_auth(&f.token).json(&json!({"path":SIBLING}))
    });
    assert_eq!(trusted.status, StatusCode::NO_CONTENT);
    assert!(remote(SIBLING));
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
