//! A node's library across a link: only the hub that manages the node reads
//! and writes it, and a node that is not linked says so.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::tools::native::skill::SKILL_FILE;
use http::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use http::{HeaderName, Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::hub_provider_accounts::managed;
use super::{KIND_FIELD, Linked, Rig, TestNode};
use crate::manage::library::{LIBRARY_PATH, test_library_roots};
use crate::routes::NODE_OFFLINE;
use crate::test_server::Reply;

const SKILL_NAME: &str = "review";
const SKILL_TEXT: &str = "---\ndescription: Review the diff\n---\nRead the diff, then review it.\n";
const SKILLS: &str = "skills";
const OWN_FIELD: &str = "own";
const NAME_FIELD: &str = "name";
const ANY_REVISION: &str = "*";
const NOT_MANAGING_KIND: &str = "not_managing";

/// The hub's path to the review skill of the node `linked` links.
fn entry_path(linked: &Linked) -> String {
    linked.path(&format!("{LIBRARY_PATH}/{SKILLS}/{SKILL_NAME}"))
}

/// Where the review skill lands in the library of the node at `root`.
fn skill_file(root: &Path) -> PathBuf {
    test_library_roots(root)
        .config
        .unwrap()
        .join(SKILLS)
        .join(SKILL_NAME)
        .join(SKILL_FILE)
}

/// Sends `method` for the entry at `path` through the hub, with `header`
/// set, a `PUT` carrying the review skill.
fn send(rig: &Rig, method: Method, path: &str, header: (HeaderName, String)) -> Reply {
    let files = json!({ "files": [{ "path": SKILL_FILE, "content": SKILL_TEXT }] });
    let put = method == Method::PUT;
    rig.hub.send(method, path, |request| {
        let request = request.bearer_auth(&rig.token).header(header.0, header.1);
        match put {
            true => request.json(&files),
            false => request,
        }
    })
}

fn create(rig: &Rig, path: &str) -> Reply {
    send(
        rig,
        Method::PUT,
        path,
        (IF_NONE_MATCH, ANY_REVISION.to_owned()),
    )
}

#[test]
fn the_managing_hub_writes_a_nodes_library() {
    let linked = managed(TestNode::local(Arc::default()));
    let path = entry_path(&linked);

    let created = create(&linked.rig, &path);

    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    assert_eq!(
        fs::read_to_string(skill_file(linked.node.root())).unwrap(),
        SKILL_TEXT
    );
    let listed = linked
        .rig
        .send(Method::GET, &linked.path(LIBRARY_PATH), None);
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    let listed: Value = serde_json::from_str(&listed.body).unwrap();
    assert_eq!(
        listed[SKILLS][OWN_FIELD][0][NAME_FIELD], SKILL_NAME,
        "{listed}"
    );

    let revision = created.headers[ETAG].to_str().unwrap().to_owned();
    let deleted = send(&linked.rig, Method::DELETE, &path, (IF_MATCH, revision));

    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(!skill_file(linked.node.root()).exists());
}

/// A node another hub manages, or none, never hands this one its library,
/// for a read or a write.
#[test_case(true ; "write")]
#[test_case(false ; "read")]
fn a_hub_that_does_not_manage_the_node_never_reaches_its_library(write: bool) {
    let linked = Linked::start(Arc::default());

    let reply = match write {
        true => create(&linked.rig, &entry_path(&linked)),
        false => linked
            .rig
            .send(Method::GET, &linked.path(LIBRARY_PATH), None),
    };

    assert_eq!(reply.status, StatusCode::FORBIDDEN, "{}", reply.body);
    let refused: Value = serde_json::from_str(&reply.body).unwrap();
    assert_eq!(refused[KIND_FIELD], NOT_MANAGING_KIND);
    assert!(!skill_file(linked.node.root()).exists());
}

#[test]
fn a_library_write_to_a_node_that_is_not_linked_says_so() {
    let linked = managed(TestNode::local(Arc::default()));
    let path = entry_path(&linked);
    linked.node.lose(linked.open);
    linked.rig.until_online(&linked.id, false);

    let reply = create(&linked.rig, &path);

    assert_eq!(
        (reply.status, reply.body.as_str()),
        (StatusCode::SERVICE_UNAVAILABLE, NODE_OFFLINE)
    );
    assert!(!skill_file(linked.node.root()).exists());
}
