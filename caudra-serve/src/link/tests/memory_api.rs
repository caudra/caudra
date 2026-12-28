//! The memory a signed-in device reads and changes through the hub: its
//! collections, their notes, bulk moves and deletes, and which nodes each
//! shared collection goes to; and a node's own memory, which only the hub
//! that manages the node reaches, through `/manage/memory`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use caudra_agent::learning::dream::placement::catalog as placement_catalog;
use caudra_agent::memory::store::MemoryStore;
use caudra_agent::memory::sync::{NodeSync, SharedMeta};
use caudra_agent::memory::visibility;
use caudra_agent::projects::{bind, unbind};
use caudra_config::spaces::SpaceContext;
use caudra_providers::tokens::estimate_tokens;
use caudra_storage::id::SpaceId;
use caudra_storage::learning::{DREAM, LearningStore};
use caudra_storage::memory_collections::{
    CollectionDraft, CollectionStoreError, CreatedBy, DEFAULT_COLLECTION, LOCAL_COLLECTION,
};
use caudra_storage::memory_journal::activity::{DEFAULT_LIMIT, MAX_LIMIT};
use caudra_storage::memory_journal::{EntryOrigin, JournalChange, MemoryJournal, Provenance};
use caudra_storage::memory_placement::UNATTENDED_POLICY;
use caudra_storage::project_identity::{ProjectId, Target};
use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectEdit, ProjectKind};
use caudra_storage::projects::local_project_id;
use caudra_storage::sessions::{SESSIONS_DB_FILE, SessionDatabase};
use caudra_storage::spaces::{ALL_SPACES, GENERAL, ItemKind};
use caudra_storage::{StateClass, StateDir};
use http::header::{ETAG, IF_NONE_MATCH};
use http::{Method, StatusCode};
use rusqlite::Connection;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;

use super::hub_provider_accounts::{manage as allow_management, managed};
use super::memory::{
    BODY, DESCRIPTION, FIRST_EDIT, FRESH, FULL, NAME, NEVER_MIRRORED, NEVER_REMOVED, Node, OTHER,
    OTHER_DESCRIPTION, REMOVE_FIELD, SETTLED, TEAM, TRAIL, asked, collection, holds, hub_row,
    joined, sharing_hub, written,
};
use super::{KIND_FIELD, Linked, Rig, StoredMessage, StoredSession, TestNode, eventually};
use crate::access::Scope;
use crate::link::api::node_path;
use crate::link::memory_api::{
    ACTIVITY_PATH, ASSIGNMENT_CHANGED, ASSIGNMENTS_PATH, Assigned, Assignments, BULK_PATH,
    COLLECTIONS_PATH, MemberOutcome, MemberRefusal, NOT_EMPTY_KIND, SEARCH_PATH, UNDELETABLE_KIND,
};
use crate::manage::memory as manage;
use crate::memory_admin::{
    ANY_REVISION, BulkResult, CAP_REACHED_KIND, CollectionDetail, CollectionView, INVALID_KIND,
    LOCAL_COLLECTION_KIND, LOCAL_PREFIX, NAME_FIELD, NAME_TAKEN_KIND, NO_COLLECTION_KIND,
    NoteOrigin, NoteText, Outcome, READ_ONLY_KIND, RESERVED_NAME, TARGETS_FIELD, unknown_project,
};
use crate::node::SELF_NODE;
use crate::precondition::{REVISION_REQUIRED_KIND, STALE_KIND};
use crate::spaces::UNKNOWN_SPACE_KIND;
use crate::test_logs::capture_logs;
use crate::test_server::Reply;

const DESCRIPTION_FIELD: &str = "description";
const ERROR_FIELD: &str = "error";
const SENSITIVE_FIELD: &str = "sensitive";
const EVERYWHERE_FIELD: &str = "everywhere";
const PROJECT_FIELD: &str = "project";
const PROJECT_ID_FIELD: &str = "project_id";
const SPACE_FIELD: &str = "space";
const SCOPES_FIELD: &str = "scopes";
const BODY_FIELD: &str = "body";
const FIELD_FIELD: &str = "field";
const CURRENT_FIELD: &str = "current";
const REVISION_FIELD: &str = "revision";
const COLLECTIONS_FIELD: &str = "collections";
const ID_FIELD: &str = "id";
const ACTION_FIELD: &str = "action";
const TO_FIELD: &str = "to";
const ITEMS_FIELD: &str = "items";
const RESULTS_FIELD: &str = "results";
const COLLECTION_FIELD: &str = "collection";
const CHANGES_FIELD: &str = "changes";
const ADD_FIELD: &str = "add";
const USED_HERE_FIELD: &str = "used_here";
/// Where a session on the hub runs.
const SESSION_CWD: &str = "/checkout";
const MOVE: &str = "move";
const DELETE: &str = "delete";
const WITH_NOTES: &str = "?with_notes=true";
const COLLECTION_PARAMETER: &str = "{collection}";
const NAME_PARAMETER: &str = "{name}";
const QUOTE: char = '"';
const BAD_NAME: &str = "Team Notes";
const BAD_PROJECT: &str = "not-a-project";
/// A catalog revision no catalog has.
const STALE_REVISION: &str = "0000000000000000";
const MISSING: &str = "missing.md";
const UNKNOWN_NODE: &str = "unknown";
const NO_SUCH_COLLECTION: &str = "nowhere";
/// A project's state directory under the hub's `projects/`.
const PROJECT: &str = "billing-0123456789abcdef";
const PROJECTS_DIR: &str = "projects";
const ALIASES_FIELD: &str = "aliases";
const PROJECT_NAME: &str = "billing";
const SPACE: &str = "Caudra";
const GENERAL_NAME: &str = "General";
const MEMORIES_DIR: &str = "memories";
/// The hub a managed node mirrors a collection from, other than the hub
/// that manages it.
const MIRRORED_FROM: &str = "hub-elsewhere";
const NOT_MANAGING_KIND: &str = "not_managing";
const MEMORY_READ_OPERATION: &str = "memory.read";
/// The first revision a collection's row has.
const FIRST_REVISION: u64 = 1;

#[test_case(false; "hub")]
#[test_case(true; "managed_node")]
fn search_finds_only_live_notes_on_the_requested_side(node: bool) {
    let linked = Linked::around(sharing_hub(), TestNode::local(Arc::default()));
    allow_management(&linked.rig, &linked.node, &linked.open);
    let rig = &linked.rig;
    let node_state = StateDir::from_path(linked.node.root().canonicalize().unwrap());
    let (state, other, path, list) = if node {
        (
            node_state,
            rig.hub_state(),
            linked.path(manage::SEARCH_PATH),
            linked.path(manage::COLLECTIONS_PATH),
        )
    } else {
        (
            rig.hub_state(),
            node_state,
            SEARCH_PATH.to_owned(),
            COLLECTIONS_PATH.to_owned(),
        )
    };
    let store = MemoryStore::global(&state, &collection(TEAM)).unwrap();
    assert_eq!(
        rig.hub.send(Method::GET, &path, |r| r).status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        crate::manage::operation(&Method::GET, manage::SEARCH_PATH),
        MEMORY_READ_OPERATION
    );
    written(&store, NAME, "# Title\nMemory needle");
    written(&store, MISSING, "# Forgotten needle");
    let db = Connection::open(state.persistent_path().join(SESSIONS_DB_FILE)).unwrap();
    db.execute(
        "INSERT INTO memory_sync_forgotten(scope,name,source) VALUES (?1,?2,'local')",
        [store.scope(), MISSING],
    )
    .unwrap();
    assert!(store.file(MISSING).unwrap().is_some());
    written(
        &MemoryStore::global(&other, &collection(TRAIL)).unwrap(),
        OTHER,
        "opposite side needle",
    );
    written(
        &MemoryStore::project(&state, PROJECT).unwrap().unwrap(),
        OTHER,
        "local needle",
    );
    let get = |q: &str| rig.send(Method::GET, &format!("{path}{q}"), None);
    assert_eq!(
        refused(&get(""), StatusCode::BAD_REQUEST, INVALID_KIND)[FIELD_FIELD],
        "q"
    );
    refused(
        &get("?q=x&collection=nowhere"),
        StatusCode::NOT_FOUND,
        NO_COLLECTION_KIND,
    );
    let results = parsed::<Value>(&get(&format!("?q=needle&collection={TEAM}")));
    assert_eq!(results["collections"], json!([]));
    assert_eq!(results["truncated"], false);
    let notes = results["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["collection"], TEAM);
    assert_eq!(notes[0]["name"], NAME);
    assert_eq!(
        notes[0]["match"],
        json!({"field":"body","text":"Memory needle","highlights":[[7,13]]})
    );
    let global = parsed::<Value>(&get(&format!("?q={TEAM}")));
    assert_eq!(global["collections"][0]["id"], TEAM);
    assert_eq!(global["collections"][0]["note_count"], 1);
    let catalog = parsed::<Value>(&rig.send(Method::GET, &list, None));
    let visible = catalog["collections"].as_array().unwrap();
    let local = &visible
        .iter()
        .find(|row| row["project"] == PROJECT)
        .unwrap()["id"];
    let hits = parsed::<Value>(&get("?q=needle"));
    let hits = hits["notes"].as_array().unwrap();
    assert_eq!(hits.len(), 2);
    assert!(hits.iter().any(|h| &h["collection"] == local));
    assert!(
        hits.iter()
            .all(|h| visible.iter().any(|row| row["id"] == h["collection"]))
    );
    let named = parsed::<Value>(&get("?q=billing"));
    assert_eq!(named["collections"][0]["match"]["text"], PROJECT_NAME);
    assert_eq!(
        parsed::<Value>(&get("?q=0123456789abcdef"))["collections"],
        json!([])
    );
}

#[test_case(false ; "hub_device")]
#[test_case(true ; "managed_node")]
fn activity_reads_only_catalog_history_and_clamps_page_size(node: bool) {
    let hub;
    let linked;
    let (rig, state, path) = if node {
        linked = managed(TestNode::local(Arc::default()));
        (
            &linked.rig,
            StateDir::from_path(linked.node.root().canonicalize().unwrap()),
            linked.path(manage::ACTIVITY_PATH),
        )
    } else {
        hub = sharing_hub();
        (&hub, hub.hub_state(), ACTIVITY_PATH.to_owned())
    };
    assert_eq!(
        rig.hub.send(Method::GET, &path, |r| r).status,
        StatusCode::UNAUTHORIZED
    );
    let journal = MemoryJournal::open(&state).unwrap();
    let changes: Vec<_> = (0..=MAX_LIMIT)
        .map(|i| JournalChange::Note {
            name: format!("audit-{i}.md"),
            body: BODY.to_owned(),
            created_ms: i,
            provenance: Provenance::default(),
        })
        .collect();
    let scope = collection(DEFAULT_COLLECTION).scope();
    journal
        .reconcile(&scope, &changes, &EntryOrigin::External, |_| true)
        .unwrap();
    journal
        .reconcile(
            &collection(NO_SUCH_COLLECTION).scope(),
            &changes[..1],
            &EntryOrigin::External,
            |_| true,
        )
        .unwrap();
    refused(
        &rig.send(
            Method::GET,
            &format!("{path}?collection={NO_SUCH_COLLECTION}"),
            None,
        ),
        StatusCode::NOT_FOUND,
        NO_COLLECTION_KIND,
    );
    let get = |query: &str| {
        let reply = rig.send(Method::GET, &format!("{path}{query}"), None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        parsed::<Value>(&reply)
    };
    let page = get("?limit=999");
    assert_eq!(
        page["entries"].as_array().unwrap().len(),
        MAX_LIMIT as usize
    );
    assert_eq!(
        get("")["entries"].as_array().unwrap().len(),
        DEFAULT_LIMIT as usize
    );
    assert_eq!(get("?limit=-1")["entries"].as_array().unwrap().len(), 1);
    let next = page["next"].as_str().unwrap();
    assert_eq!(
        get(&format!("?before={next}&collection={DEFAULT_COLLECTION}")),
        json!({
            "entries": [{"at_ms":0, "collection":DEFAULT_COLLECTION,"name":"audit-0.md","present":true,"action":"created","origin":{"kind":"external"}}],"next":null
        })
    );
}

#[test_case("action")]
#[test_case("by")]
fn activity_rejects_unknown_filter_values(field: &str) {
    let rig = sharing_hub();
    let reply = rig.send(
        Method::GET,
        &format!("{ACTIVITY_PATH}?{field}=unknown"),
        None,
    );
    let refusal = refused(&reply, StatusCode::BAD_REQUEST, INVALID_KIND);
    assert_eq!(refusal[FIELD_FIELD], field);
}

#[test]
fn activity_on_a_node_requires_management_and_is_a_memory_read() {
    let linked = Linked::start(Arc::default());
    refused(
        &linked
            .rig
            .send(Method::GET, &linked.path(manage::ACTIVITY_PATH), None),
        StatusCode::FORBIDDEN,
        NOT_MANAGING_KIND,
    );
    assert_eq!(
        crate::manage::operation(&Method::GET, manage::ACTIVITY_PATH),
        MEMORY_READ_OPERATION
    );
}

fn collection_path(id: &str) -> String {
    format!("{COLLECTIONS_PATH}/{id}")
}

fn note_path(id: &str, name: &str) -> String {
    format!("{COLLECTIONS_PATH}/{id}/notes/{name}")
}

fn parsed<T: DeserializeOwned>(reply: &Reply) -> T {
    serde_json::from_str(&reply.body).unwrap_or_else(|error| panic!("{error}: {}", reply.body))
}

fn etag(reply: &Reply) -> String {
    reply.headers[ETAG]
        .to_str()
        .unwrap()
        .trim_matches(QUOTE)
        .to_owned()
}

/// Sends `method` for `path` with `If-None-Match: *`.
fn creating(rig: &Rig, method: Method, path: &str, body: Value) -> Reply {
    rig.hub.send(method, path, |request| {
        request
            .bearer_auth(&rig.token)
            .header(IF_NONE_MATCH, ANY_REVISION)
            .json(&body)
    })
}

fn create(rig: &Rig, draft: Value) -> Reply {
    creating(rig, Method::POST, COLLECTIONS_PATH, draft)
}

fn remove_read(rig: &Rig, path: &str, revision: &str, generation: &str) -> Reply {
    rig.hub.send(Method::DELETE, path, |r| {
        r.bearer_auth(&rig.token)
            .header(http::header::IF_MATCH, format!("\"{revision}\""))
            .header("if-collection-generation", generation)
    })
}

/// Asserts `reply` refused with `status` and `kind`, and answers its body.
fn refused(reply: &Reply, status: StatusCode, kind: &str) -> Value {
    assert_eq!(reply.status, status, "{}", reply.body);
    let body: Value = parsed(reply);
    assert_eq!(body[KIND_FIELD], kind, "{body}");
    body
}

/// Collection `matches` as the hub lists it.
fn listed(rig: &Rig, field: &str, matches: &str) -> CollectionView {
    serde_json::from_value(listed_json(rig, field, matches)).unwrap()
}

/// Collection `matches` as the hub's listing spells it.
fn listed_json(rig: &Rig, field: &str, matches: &str) -> Value {
    let catalog: Value = parsed(&rig.send(Method::GET, COLLECTIONS_PATH, None));
    catalog[COLLECTIONS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view[field] == matches)
        .unwrap_or_else(|| panic!("{catalog}"))
        .clone()
}

/// Whether the hub's assignments name `holder` for collection `name`.
fn assigned_to(rig: &Rig, name: &str, holder: &str) -> bool {
    let listed: Assignments = parsed(&rig.send(Method::GET, ASSIGNMENTS_PATH, None));
    listed
        .assignments
        .iter()
        .find(|assignment| assignment.collection == name)
        .unwrap_or_else(|| panic!("{listed:?}"))
        .nodes
        .contains(holder)
}

/// Sends `changes` to the assignments at the catalog's revision, and
/// answers each result's outcome and reason.
fn assigned(rig: &Rig, changes: Value) -> Vec<(MemberOutcome, Option<MemberRefusal>)> {
    let reply = rig.matching(
        Method::POST,
        ASSIGNMENTS_PATH,
        &rig.catalog_revision(),
        Some(json!({ CHANGES_FIELD: changes })),
    );
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    parsed::<Assigned>(&reply)
        .results
        .into_iter()
        .map(|result| (result.outcome, result.reason))
        .collect()
}

/// Each note of collection `id` on the hub, with its revision.
fn revisions(rig: &Rig, id: &str) -> BTreeMap<String, u64> {
    let reply = rig.send(Method::GET, &collection_path(id), None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    parsed::<CollectionDetail>(&reply)
        .notes
        .into_iter()
        .map(|note| (note.name, note.revision))
        .collect()
}

fn bulk(rig: &Rig, revision: &str, mut action: Value, items: &[(&str, &str, u64)]) -> Reply {
    action[ITEMS_FIELD] = items
        .iter()
        .map(|(id, name, revision)| {
            json!({ COLLECTION_FIELD: id, NAME_FIELD: name, REVISION_FIELD: revision })
        })
        .collect();
    rig.matching(Method::POST, BULK_PATH, revision, Some(action))
}

/// The hub's path to the [`TEAM`] route `route` of the node `linked` links,
/// naming [`NAME`] for a note.
fn on_node(linked: &Linked, route: &str) -> String {
    linked.path(
        &route
            .replace(COLLECTION_PARAMETER, TEAM)
            .replace(NAME_PARAMETER, NAME),
    )
}

#[test]
fn placement_review_get_uses_only_existing_bindings_and_aliases() {
    let rig = sharing_hub();
    let state = rig.hub_state();
    let mut db = SessionDatabase::open_state(&state.for_class(StateClass::Persistent)).unwrap();
    let unbound = tempfile::tempdir().unwrap();
    let cwd = unbound.path().to_str().unwrap();
    db.save(
        &StoredSession::<StoredMessage, Value, Value>::new("test", cwd),
        None,
    )
    .unwrap();
    let bound = tempfile::tempdir().unwrap();
    let registry = db.project_registry();
    let old = registry
        .create(FRESH, ProjectKind::Folder, LOCAL_NODE, false)
        .unwrap()
        .id;
    let target = registry
        .create(TEAM, ProjectKind::Folder, LOCAL_NODE, false)
        .unwrap()
        .id;
    caudra_agent::projects::bind(&state, bound.path(), target, DecidedBy::Operator).unwrap();
    let path = |name| format!("{}/placement-review", collection_path(name));
    assert_eq!(
        create(
            &rig,
            json!({"name":FRESH,"sensitive":true,"targets":[{"project":old}]})
        )
        .status,
        StatusCode::CREATED
    );
    registry.merge(old, target).unwrap();
    assert_eq!(
        create(&rig, json!({"name":TRAIL,"everywhere":true})).status,
        StatusCode::CREATED
    );
    let snapshot = || {
        (
            registry.list().unwrap(),
            registry.bindings().unwrap(),
            registry.aliases().unwrap(),
            registry.evidence(target).unwrap(),
        )
    };
    let before = snapshot();
    let choices: Value = parsed(&rig.send(Method::GET, &path(FRESH), None));
    assert_eq!(
        choices["projects"],
        json!([{"id":bound.path(),"label":bound.path()}])
    );
    let status: Value =
        parsed(&rig.send(Method::GET, &format!("{}?project={cwd}", path(TRAIL)), None));
    assert_eq!(status["project"], cwd);
    assert_eq!(snapshot(), before);
}

#[test_case(false ; "hub")]
#[test_case(true ; "managed_node")]
fn placement_review_requires_current_tab_and_can_replace_legacy_job_without_worker(node: bool) {
    let hub;
    let linked;
    let (rig, state, detail) = if node {
        linked = managed(TestNode::local(Arc::default()));
        let state = StateDir::from_path(linked.node.root().canonicalize().unwrap());
        NodeSync::open(state.clone(), MIRRORED_FROM.to_owned())
            .unwrap()
            .adopt(&SharedMeta {
                revision: FIRST_REVISION,
                ..asked(TEAM)
            })
            .unwrap();
        (
            &linked.rig,
            state,
            on_node(&linked, manage::COLLECTION_PATH),
        )
    } else {
        hub = sharing_hub();
        assert_eq!(
            create(&hub, json!({"name":TEAM,"everywhere":true})).status,
            StatusCode::CREATED
        );
        (&hub, hub.hub_state(), collection_path(TEAM))
    };
    let dir = tempfile::tempdir().unwrap();
    caudra_agent::memory::visibility::session_resolver(&state).project_for(dir.path(), GENERAL);
    let path = format!("{detail}/placement-review");
    let revision = parsed::<CollectionDetail>(&rig.send(Method::GET, &detail, None))
        .collection
        .meta
        .revision
        .to_string();
    let start = |body| rig.matching(Method::POST, &path, &revision, Some(body));
    let read = || {
        parsed::<Value>(&rig.send(
            Method::GET,
            &format!("{path}?project={}", dir.path().display()),
            None,
        ))
    };
    for request in [
        json!({"project":dir.path()}),
        json!({"project":dir.path(), "policy":"unknown"}),
    ] {
        let body = refused(
            &start(request),
            StatusCode::CONFLICT,
            "placement_policy_changed",
        );
        assert!(
            body[ERROR_FIELD]
                .as_str()
                .unwrap()
                .contains("Reload this page")
        );
        assert!(read()["review"].is_null());
    }
    let current = || {
        let reply = start(json!({"project":dir.path(), "policy":UNATTENDED_POLICY}));
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        parsed::<Value>(&reply)["review"].clone()
    };
    let job = current()["id"].as_i64().unwrap();
    let db = Connection::open(state.persistent_path().join(SESSIONS_DB_FILE)).unwrap();
    db.execute("UPDATE memory_placement_jobs SET spec=json_set(spec,'$.policy','obsolete'),status='running' WHERE id=?1", [job]).unwrap();
    assert_eq!(read()["review"]["status"], "stale");
    let fresh = current();
    assert_eq!(fresh["status"], "queued");
    assert_ne!(fresh["id"], job);
}

#[test]
fn placement_review_selects_one_visible_project_and_does_not_apply_its_draft() {
    let rig = sharing_hub();
    let state = rig.hub_state();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let resolver = caudra_agent::memory::visibility::session_resolver(&state);
    for dir in [&first, &second] {
        resolver.project_for(dir.path(), GENERAL);
    }
    let created = create(
        &rig,
        json!({"name":FRESH,"description":DESCRIPTION,"everywhere":true}),
    );
    let revision = etag(&created);
    let path = format!("{}/placement-review", collection_path(FRESH));
    let choices: Value = parsed(&rig.send(Method::GET, &path, None));
    assert!(choices["project"].is_null());
    assert!(choices["projects"].as_array().unwrap().len() >= 2);
    let start = json!({"project": first.path(),"draft":{"description":OTHER_DESCRIPTION}});
    let rejected = rig.matching(
        Method::POST,
        &path,
        &revision,
        Some(json!({"project":"not-an-option", "policy":UNATTENDED_POLICY})),
    );
    assert_ne!(rejected.status, StatusCode::OK);
    let scheduled = rig.matching(Method::POST, &path, &revision, Some(start));
    assert_eq!(scheduled.status, StatusCode::OK, "{}", scheduled.body);
    let status: Value = parsed(&scheduled);
    assert_eq!(status["review"]["status"], "queued");
    assert_eq!(status["review"]["preview"], true);
    let id = status["review"]["id"].as_i64().unwrap();
    let selected = format!("{path}?project={}", first.path().display());
    let current: Value = parsed(&rig.send(Method::GET, &selected, None));
    assert!(current["review"].is_null());
    let pinned: Value = parsed(&rig.send(Method::GET, &format!("{selected}&job={id}"), None));
    assert_eq!(pinned["review"], status["review"]);
    let other = format!("{path}?project={}&job={id}", second.path().display());
    assert_eq!(
        rig.send(Method::GET, &other, None).status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        status["changes"],
        json!([{"field":"description","before":DESCRIPTION,"after":OTHER_DESCRIPTION}])
    );
    assert_eq!(listed(&rig, ID_FIELD, FRESH).meta.description, DESCRIPTION);

    let schedule = |draft| rig.matching(Method::POST, &path, &revision, Some(draft));
    let another = json!({"project": first.path(), "policy":UNATTENDED_POLICY, "draft": {"belongs": "signed releases"}});
    let queued: Value = parsed(&schedule(another.clone()));
    assert_eq!(queued["review"]["preview"], true);
    assert_ne!(queued["review"]["id"], id);
    assert_eq!(
        parsed::<Value>(&schedule(another))["review"],
        queued["review"]
    );
    assert_eq!(
        parsed::<Value>(&rig.send(Method::GET, &format!("{selected}&job={id}"), None))["review"]["status"],
        "superseded"
    );
    let real: Value = parsed(&schedule(
        json!({"project":first.path(),"policy":UNATTENDED_POLICY}),
    ));
    assert_eq!(real["review"]["preview"], false);
    let reload = parsed::<Value>(&rig.send(Method::GET, &path, None));
    assert_eq!(reload["project"], json!(first.path()));
    assert_eq!(reload["review"], real["review"]);
    assert_eq!(real["reason"], "new");
    assert_eq!(real["up_to_date"], false);
    // Both earlier previews are still readable with their own diff and counts.
    for old in [&status, &queued] {
        let old_id = &old["review"]["id"];
        let polled: Value =
            parsed(&rig.send(Method::GET, &format!("{selected}&job={old_id}"), None));
        let mut expected = old["review"].clone();
        expected["status"] = json!("superseded");
        assert_eq!(polled["review"], expected);
        assert_eq!(polled["changes"], old["changes"]);
    }
    let conflict = refused(
        &schedule(json!({"project":first.path(),"draft":{}})),
        StatusCode::CONFLICT,
        "placement_busy",
    );
    assert_eq!(
        conflict["review"],
        json!({"id":real["review"]["id"],"preview":false,"status":"queued"})
    );
}

#[test]
fn placement_review_keeps_first_edit_diff_separate_from_incremental_work() {
    let rig = sharing_hub();
    let state = rig.hub_state();
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().to_str().unwrap();
    caudra_agent::memory::visibility::session_resolver(&state).project_for(dir.path(), GENERAL);
    let created = create(
        &rig,
        json!({"name":FRESH,"description":DESCRIPTION,"everywhere":true}),
    );
    let path = collection_path(FRESH);
    let edited = rig.matching(
        Method::PATCH,
        &path,
        &etag(&created),
        Some(json!({"description":OTHER_DESCRIPTION})),
    );
    assert_eq!(edited.status, StatusCode::OK);
    let store = rig.hub_store(FRESH);
    written(&store, NAME, BODY);
    let review = format!("{path}/placement-review");
    let status = |job| {
        parsed::<Value>(&rig.send(
            Method::GET,
            &format!("{review}?project={cwd}&job={job}"),
            None,
        ))
    };
    let start = |body| {
        rig.matching(
            Method::POST,
            &review,
            &listed(&rig, ID_FIELD, FRESH).meta.revision.to_string(),
            Some(body),
        )
    };
    let real = || parsed::<Value>(&start(json!({"project":cwd,"policy":UNATTENDED_POLICY})));
    let scheduled = real();
    let job = scheduled["review"]["id"].as_i64().unwrap();
    let diff = json!([{"field":"description","before":DESCRIPTION,"after":OTHER_DESCRIPTION}]);
    assert_eq!(scheduled["reason"], "edited");
    assert_eq!(scheduled["changes"], diff);
    let scopes = placement_catalog(&state, dir.path())
        .unwrap()
        .into_keys()
        .collect::<Vec<_>>();
    let journal = MemoryJournal::open(&state).unwrap();
    let learning = LearningStore::open(&state).unwrap();
    let batch = |job| {
        let run = learning
            .begin(cwd, "worker", 1, 10000, 0, DREAM, None)
            .unwrap()
            .unwrap()
            .id;
        (
            run,
            journal
                .placement_batch(
                    job,
                    run,
                    &scopes,
                    &caudra_agent::projects::binding_location(dir.path()).0,
                )
                .unwrap(),
        )
    };
    let (run, items) = batch(job);
    assert_eq!(items.len(), 1);
    let busy = refused(
        &start(json!({"project":cwd,"draft":{}})),
        StatusCode::CONFLICT,
        "placement_busy",
    );
    assert_eq!(
        busy["review"],
        json!({"id":job,"status":"running","preview":false})
    );
    written(&store, OTHER, BODY);
    journal.placement_result(run, 0, "kept").unwrap();
    let (run, items) = batch(job);
    assert_eq!(items[0].name, OTHER);
    journal.placement_result(run, 0, "skipped").unwrap();
    assert!(batch(job).1.is_empty());
    let dirty = status(job);
    assert_eq!(dirty["review"]["status"], "completed");
    assert_eq!(dirty["changes"], diff);
    assert_eq!(dirty["current_changes"], json!([]));
    assert_eq!(dirty["current_reason"], "manual");
    assert_eq!(dirty["up_to_date"], false);
    let incremental = real();
    let next = incremental["review"]["id"].as_i64().unwrap();
    assert_eq!(incremental["review"]["total"], 1);
    let (run, items) = batch(next);
    assert_eq!(items[0].name, OTHER);
    journal.placement_result(run, 0, "kept").unwrap();
    assert!(batch(next).1.is_empty());
    assert_eq!(status(next)["up_to_date"], true);
    written(&store, NAME, FIRST_EDIT);
    assert_eq!(status(next)["up_to_date"], false);
    assert_eq!(status(job)["changes"], diff);
}

#[test]
fn the_api_needs_a_device_and_reads_the_hubs_files() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);

    let anonymous = rig
        .hub
        .send(Method::GET, COLLECTIONS_PATH, |request| request);
    let catalog = rig.send(Method::GET, COLLECTIONS_PATH, None);
    let note: NoteText = parsed(&rig.send(Method::GET, &note_path(TEAM, NAME), None));

    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        etag(&catalog),
        parsed::<Value>(&catalog)[REVISION_FIELD].as_str().unwrap()
    );
    let team = listed(&rig, ID_FIELD, TEAM);
    assert_eq!(
        (team.note_count, team.tokens),
        (1, u64::from(estimate_tokens(BODY)))
    );
    let members: Vec<&str> = team
        .members
        .iter()
        .map(|member| member.id.as_str())
        .collect();
    assert_eq!(members, [node.id.as_str()]);
    assert_eq!(note.body, BODY);
}

#[test]
fn a_collection_is_created_changed_and_deleted_at_its_revision() {
    let rig = sharing_hub();

    let created = create(
        &rig,
        json!({ NAME_FIELD: FRESH, DESCRIPTION_FIELD: DESCRIPTION }),
    );
    let again = create(&rig, json!({ NAME_FIELD: FRESH }));

    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let view: CollectionView = parsed(&created);
    assert_eq!(view.id, FRESH);
    assert_eq!(view.meta.created_by, CreatedBy::Operator);
    let first = view.meta.revision.to_string();
    assert_eq!(etag(&created), first);
    refused(&again, StatusCode::CONFLICT, NAME_TAKEN_KIND);
    let path = collection_path(FRESH);
    let described = json!({ DESCRIPTION_FIELD: OTHER_DESCRIPTION });

    let stale = rig.matching(
        Method::PATCH,
        &path,
        &(view.meta.revision + 1).to_string(),
        Some(described.clone()),
    );
    let changed = rig.matching(Method::PATCH, &path, &first, Some(described));

    let stale = refused(&stale, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    assert_eq!(stale[CURRENT_FIELD][REVISION_FIELD], view.meta.revision);
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    let changed: CollectionView = parsed(&changed);
    assert_eq!(changed.meta.description, OTHER_DESCRIPTION);
    assert_ne!(changed.meta.revision, view.meta.revision);

    let generation = view.generation.as_deref().unwrap();
    let stale = remove_read(&rig, &path, &first, generation);
    let deleted = remove_read(&rig, &path, &changed.meta.revision.to_string(), generation);

    refused(&stale, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert!(hub_row(&rig, FRESH).is_none());
    let replacement: CollectionView = parsed(&create(&rig, json!({ NAME_FIELD: FRESH })));
    assert_eq!(view.meta.revision, replacement.meta.revision);
    refused(
        &remove_read(&rig, &path, &first, generation),
        StatusCode::PRECONDITION_FAILED,
        STALE_KIND,
    );
    assert!(hub_row(&rig, FRESH).is_some());
}

#[test]
fn a_collection_is_created_only_with_if_none_match() {
    let rig = sharing_hub();

    let reply = rig.send(
        Method::POST,
        COLLECTIONS_PATH,
        Some(json!({ NAME_FIELD: FRESH })),
    );

    refused(
        &reply,
        StatusCode::PRECONDITION_REQUIRED,
        REVISION_REQUIRED_KIND,
    );
    assert!(hub_row(&rig, FRESH).is_none());
}

#[test_case(NAME_FIELD ; "a_name_out_of_its_alphabet")]
#[test_case(TARGETS_FIELD ; "a_target_naming_no_project")]
#[test_case(EVERYWHERE_FIELD ; "targets_on_a_collection_seen_everywhere")]
fn an_invalid_collection_is_refused_naming_its_field(field: &str) {
    let rig = sharing_hub();
    let target = json!({ PROJECT_FIELD: ProjectId::generate().to_string() });
    let draft = match field {
        NAME_FIELD => json!({ NAME_FIELD: BAD_NAME }),
        TARGETS_FIELD => {
            json!({ NAME_FIELD: FRESH, TARGETS_FIELD: [{ PROJECT_FIELD: BAD_PROJECT }] })
        }
        _ => json!({ NAME_FIELD: FRESH, EVERYWHERE_FIELD: true, TARGETS_FIELD: [target] }),
    };

    let reply = create(&rig, draft);

    let refusal = refused(&reply, StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND);
    assert_eq!(refusal[FIELD_FIELD], field);
    assert!(hub_row(&rig, FRESH).is_none());
}

#[test_case(Some(SPACE), SPACE ; "the_space_it_names")]
#[test_case(Some(GENERAL_NAME), GENERAL_NAME ; "general_by_its_id")]
#[test_case(None, GENERAL_NAME ; "general_when_it_names_none")]
fn a_new_collection_belongs_to(named: Option<&str>, home: &str) {
    let rig = sharing_hub();
    let database = registry_database(&rig);
    let spaces = database.spaces();
    spaces.made(SPACE);
    let id = |name| spaces.tree().unwrap().find(name).unwrap();
    let mut draft = json!({ NAME_FIELD: FRESH });
    if let Some(space) = named {
        draft[SPACE_FIELD] = json!(id(space));
    }

    let created = create(&rig, draft);

    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let held_by = spaces.tree().unwrap().home(ItemKind::Memory, FRESH);
    assert_eq!(held_by, id(home));
}

#[test_case(SpaceId::generate() ; "nobody_knows")]
#[test_case(ALL_SPACES ; "that_only_holds_limits")]
fn no_collection_is_created_in_a_space(space: SpaceId) {
    let rig = sharing_hub();

    let reply = create(&rig, json!({ NAME_FIELD: FRESH, SPACE_FIELD: space }));

    refused(&reply, StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND);
    assert!(hub_row(&rig, FRESH).is_none());
}

#[test_case(SpaceId::generate() ; "nobody_knows")]
#[test_case(ALL_SPACES ; "that_only_holds_limits")]
fn no_memory_is_searched_in_a_space(space: SpaceId) {
    let rig = sharing_hub();

    let path = format!("{SEARCH_PATH}?q={TEAM}&{SPACE_FIELD}={space}");
    let reply = rig.send(Method::GET, &path, None);

    refused(&reply, StatusCode::NOT_FOUND, UNKNOWN_SPACE_KIND);
}

/// A folder that nobody bound is in the space of the one around it.
#[test]
fn notes_name_the_project_whose_space_they_are_in() {
    let rig = sharing_hub();
    let state = rig.hub_state();
    let root = TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    let bound = root.join(PROJECT_NAME);
    let [inside, apart] = [bound.join("inside"), root.join("apart")];
    for folder in [&inside, &apart] {
        fs::create_dir_all(folder).unwrap();
        unbind(&state, folder).unwrap();
    }
    let project = registered(&rig);
    bind(&state, &bound, project, DecidedBy::Operator).unwrap();
    let folders = [bound, inside, apart].map(|folder| local_project_id(&folder));
    for folder in &folders {
        let store = MemoryStore::project(&state, folder).unwrap().unwrap();
        written(&store, NAME, BODY);
    }
    let named = || {
        folders.each_ref().map(|folder| {
            let view = listed_json(&rig, PROJECT_FIELD, folder);
            view.get(PROJECT_ID_FIELD).cloned()
        })
    };

    let undivided = named();
    registry_database(&rig).spaces().made(SPACE);
    let divided = named();

    assert_eq!(undivided, [None, None, None]);
    let project = Some(json!(project));
    assert_eq!(divided, [project.clone(), project, None]);
}

/// A project in the hub's own registry.
fn registered(rig: &Rig) -> ProjectId {
    registry_database(rig)
        .project_registry()
        .create(PROJECT_NAME, ProjectKind::Git, LOCAL_NODE, false)
        .unwrap()
        .id
}

fn registry_database(rig: &Rig) -> SessionDatabase {
    let links = rig.hub.server.links().unwrap();
    SessionDatabase::open_state(&links.store.for_class(StateClass::Persistent)).unwrap()
}

fn targeting(projects: &[ProjectId]) -> Value {
    projects
        .iter()
        .map(|project| json!({ PROJECT_FIELD: project.to_string() }))
        .collect()
}

#[test]
fn a_target_names_a_project_this_machine_knows() {
    let rig = sharing_hub();
    let known = registered(&rig);
    let unknown = ProjectId::generate();

    let refused_create = create(
        &rig,
        json!({ NAME_FIELD: FRESH, TARGETS_FIELD: targeting(&[unknown]) }),
    );
    let created = create(
        &rig,
        json!({ NAME_FIELD: FRESH, TARGETS_FIELD: targeting(&[known]) }),
    );
    let view: CollectionView = parsed(&created);
    let refused_change = rig.matching(
        Method::PATCH,
        &collection_path(FRESH),
        &view.meta.revision.to_string(),
        Some(json!({ TARGETS_FIELD: targeting(&[known, unknown]) })),
    );

    for reply in [&refused_create, &refused_change] {
        let refusal = refused(reply, StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND);
        assert_eq!(refusal[FIELD_FIELD], TARGETS_FIELD);
        assert_eq!(refusal[ERROR_FIELD], unknown_project(unknown));
    }
    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    let only_known = vec![Target {
        project: known,
        subpath: None,
    }];
    assert_eq!(view.meta.targets, only_known);
    assert_eq!(hub_row(&rig, FRESH).unwrap().targets, only_known);
}

#[test]
fn a_target_outlives_its_project_and_keeps_the_collection_changeable() {
    let rig = sharing_hub();
    let gone = registered(&rig);
    let created: CollectionView = parsed(&create(
        &rig,
        json!({ NAME_FIELD: FRESH, TARGETS_FIELD: targeting(&[gone]) }),
    ));
    assert!(
        registry_database(&rig)
            .project_registry()
            .delete(gone)
            .unwrap()
    );

    let read = rig.send(Method::GET, &collection_path(FRESH), None);
    let changed = rig.matching(
        Method::PATCH,
        &collection_path(FRESH),
        &created.meta.revision.to_string(),
        Some(json!({ DESCRIPTION_FIELD: OTHER_DESCRIPTION, TARGETS_FIELD: targeting(&[gone]) })),
    );

    assert_eq!(read.status, StatusCode::OK, "{}", read.body);
    assert_eq!(
        parsed::<CollectionDetail>(&read).collection.meta.targets,
        created.meta.targets
    );
    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    let changed: CollectionView = parsed(&changed);
    assert_eq!(
        (changed.meta.description.as_str(), changed.meta.targets),
        (OTHER_DESCRIPTION, created.meta.targets)
    );
}

#[test]
fn a_collection_named_local_is_refused_as_reserved() {
    let rig = sharing_hub();

    let reply = create(&rig, json!({ NAME_FIELD: LOCAL_COLLECTION }));

    let refusal = refused(&reply, StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND);
    assert_eq!(refusal[FIELD_FIELD], NAME_FIELD);
    assert_eq!(refusal[ERROR_FIELD], RESERVED_NAME);
}

#[test]
fn a_collection_past_the_cap_is_refused() {
    let rig = sharing_hub();
    let journal = rig.hub_journal();
    for made in 0.. {
        match journal.collections().create(
            &collection(&format!("{FULL}{made}")),
            &CollectionDraft::default(),
            CreatedBy::Operator,
            GENERAL,
        ) {
            Ok(_) => {}
            Err(CollectionStoreError::CapReached) => break,
            Err(error) => panic!("{error}"),
        }
    }

    let reply = create(&rig, json!({ NAME_FIELD: FRESH }));

    refused(&reply, StatusCode::CONFLICT, CAP_REACHED_KIND);
}

#[test]
fn the_operator_clears_what_an_agent_marked_sensitive() {
    let rig = sharing_hub();
    let made = rig
        .hub_journal()
        .collections()
        .create(
            &collection(TEAM),
            &CollectionDraft {
                sensitive: true,
                ..CollectionDraft::default()
            },
            CreatedBy::Agent,
            GENERAL,
        )
        .unwrap();

    let reply = rig.matching(
        Method::PATCH,
        &collection_path(TEAM),
        &made.revision.to_string(),
        Some(json!({ SENSITIVE_FIELD: false })),
    );

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    assert!(!hub_row(&rig, TEAM).unwrap().sensitive);
}

#[test]
fn a_collection_with_notes_goes_only_with_them_and_leaves_every_node() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM]);
    holds(&node, TEAM, NAME, Some(BODY));
    let revision = hub_row(&rig, TEAM).unwrap().revision.to_string();

    let generation = listed(&rig, ID_FIELD, TEAM).generation.unwrap();
    let kept = remove_read(&rig, &collection_path(TEAM), &revision, &generation);
    let deleted = remove_read(
        &rig,
        &format!("{}{WITH_NOTES}", collection_path(TEAM)),
        &revision,
        &generation,
    );

    refused(&kept, StatusCode::CONFLICT, NOT_EMPTY_KIND);
    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    eventually(NEVER_REMOVED, || !node.mirrors(TEAM));
    assert!(hub_row(&rig, TEAM).is_none());
    assert!(rig.hub_journal().sync_members(TEAM).unwrap().is_empty());
}

#[test]
fn the_catalog_lists_the_default_collection_before_any_session_wrote_to_it() {
    let rig = sharing_hub();
    assert!(hub_row(&rig, DEFAULT_COLLECTION).is_none());

    let fallback = listed(&rig, ID_FIELD, DEFAULT_COLLECTION);

    assert_eq!(
        (fallback.meta.created_by, fallback.note_count),
        (CreatedBy::System, 0)
    );
    assert!(fallback.meta.everywhere);
}

#[test]
fn the_default_collection_is_never_deleted() {
    let rig = sharing_hub();
    rig.hub_store(DEFAULT_COLLECTION);
    let revision = hub_row(&rig, DEFAULT_COLLECTION).unwrap().revision;

    let reply = rig.matching(
        Method::DELETE,
        &collection_path(DEFAULT_COLLECTION),
        &revision.to_string(),
        None,
    );

    refused(&reply, StatusCode::CONFLICT, UNDELETABLE_KIND);
    assert!(hub_row(&rig, DEFAULT_COLLECTION).is_some());
}

#[test]
fn a_note_changes_only_at_the_revision_it_was_read_at() {
    let rig = sharing_hub();
    rig.hub_store(TEAM);
    let path = note_path(TEAM, NAME);

    let created = creating(&rig, Method::PUT, &path, json!({ BODY_FIELD: BODY }));
    let again = creating(&rig, Method::PUT, &path, json!({ BODY_FIELD: BODY }));

    assert_eq!(created.status, StatusCode::CREATED, "{}", created.body);
    refused(&again, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    let first = etag(&created);

    let edited = rig.matching(
        Method::PUT,
        &path,
        &first,
        Some(json!({ BODY_FIELD: FIRST_EDIT })),
    );
    let stale = rig.matching(
        Method::PUT,
        &path,
        &first,
        Some(json!({ BODY_FIELD: BODY })),
    );
    let stale_delete = rig.matching(Method::DELETE, &path, &first, None);

    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    let second = etag(&edited);
    assert_ne!(second, first);
    let stale = refused(&stale, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    assert_eq!(stale[CURRENT_FIELD].to_string(), second);
    refused(&stale_delete, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    let read: NoteText = parsed(&rig.send(Method::GET, &path, None));
    assert_eq!(read.body, FIRST_EDIT);
    assert_eq!(read.note.origin, NoteOrigin::External);

    let deleted = rig.matching(Method::DELETE, &path, &second, None);

    assert_eq!(deleted.status, StatusCode::NO_CONTENT, "{}", deleted.body);
    assert_eq!(
        rig.send(Method::GET, &path, None).status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(rig.hub_store(TEAM).file(NAME).unwrap(), None);
}

#[test]
fn a_bulk_change_at_a_stale_catalog_changes_nothing() {
    let rig = sharing_hub();
    written(&rig.hub_store(TEAM), NAME, BODY);
    let revision = revisions(&rig, TEAM)[NAME];

    let reply = bulk(
        &rig,
        STALE_REVISION,
        json!({ ACTION_FIELD: DELETE }),
        &[(TEAM, NAME, revision)],
    );

    refused(&reply, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    assert_eq!(
        rig.hub_store(TEAM).file(NAME).unwrap().as_deref(),
        Some(BODY)
    );
}

#[test]
fn a_bulk_move_answers_what_became_of_each_note() {
    let rig = sharing_hub();
    for note in [NAME, OTHER, SETTLED] {
        written(&rig.hub_store(TEAM), note, BODY);
    }
    written(&rig.hub_store(TRAIL), OTHER, FIRST_EDIT);
    let held = revisions(&rig, TEAM);

    let reply = bulk(
        &rig,
        &rig.catalog_revision(),
        json!({ ACTION_FIELD: MOVE, TO_FIELD: TRAIL }),
        &[
            (TEAM, NAME, held[NAME]),
            (TEAM, OTHER, held[OTHER]),
            (TEAM, SETTLED, held[SETTLED] + 1),
            (TEAM, MISSING, held[NAME]),
        ],
    );

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let results: Vec<BulkResult> =
        serde_json::from_value(parsed::<Value>(&reply)[RESULTS_FIELD].clone()).unwrap();
    let outcomes: Vec<Outcome> = results.iter().map(|result| result.outcome).collect();
    assert_eq!(
        outcomes,
        [
            Outcome::Moved,
            Outcome::Taken,
            Outcome::Stale,
            Outcome::Missing
        ]
    );
    let (team, trail) = (rig.hub_store(TEAM), rig.hub_store(TRAIL));
    assert_eq!(team.file(NAME).unwrap(), None);
    assert_eq!(trail.file(NAME).unwrap().as_deref(), Some(BODY));
    assert_eq!(team.file(OTHER).unwrap().as_deref(), Some(BODY));
    assert_eq!(trail.file(OTHER).unwrap().as_deref(), Some(FIRST_EDIT));
    assert_eq!(team.file(SETTLED).unwrap().as_deref(), Some(BODY));
}

#[test]
fn a_bulk_move_on_the_hub_reaches_its_nodes() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    written(&rig.hub_store(TEAM), NAME, BODY);
    joined(&rig, &node, &[TEAM, TRAIL]);
    holds(&node, TEAM, NAME, Some(BODY));
    let revision = revisions(&rig, TEAM)[NAME];

    let reply = bulk(
        &rig,
        &rig.catalog_revision(),
        json!({ ACTION_FIELD: MOVE, TO_FIELD: TRAIL }),
        &[(TEAM, NAME, revision)],
    );

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    holds(&node, TRAIL, NAME, Some(BODY));
    holds(&node, TEAM, NAME, None);
}

#[test]
fn assignments_add_and_remove_nodes_and_refuse_what_they_cannot_name() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    let ungranted = Node::paired(&rig);
    let narrowed = rig.send(
        Method::PATCH,
        &node_path(&ungranted.id),
        Some(json!({ SCOPES_FIELD: [Scope::Sessions.name()] })),
    );
    assert_eq!(narrowed.status, StatusCode::OK, "{}", narrowed.body);
    rig.hub_store(TEAM);
    let changes = json!({ CHANGES_FIELD: [
        { COLLECTION_FIELD: TEAM, ADD_FIELD: [&node.id, UNKNOWN_NODE, &ungranted.id] },
        { COLLECTION_FIELD: NO_SUCH_COLLECTION, ADD_FIELD: [&node.id] },
    ] });

    let stale = rig.matching(
        Method::POST,
        ASSIGNMENTS_PATH,
        STALE_REVISION,
        Some(changes.clone()),
    );
    let assigned = rig.matching(
        Method::POST,
        ASSIGNMENTS_PATH,
        &rig.catalog_revision(),
        Some(changes),
    );

    refused(&stale, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    assert_eq!(assigned.status, StatusCode::OK, "{}", assigned.body);
    let assigned: Assigned = parsed(&assigned);
    let answers: Vec<_> = assigned
        .results
        .iter()
        .map(|result| (result.outcome, result.reason))
        .collect();
    assert_eq!(
        answers,
        [
            (MemberOutcome::Added, None),
            (MemberOutcome::Refused, Some(MemberRefusal::UnknownNode)),
            (MemberOutcome::Refused, Some(MemberRefusal::NoMemoryGrant)),
            (
                MemberOutcome::Refused,
                Some(MemberRefusal::UnknownCollection)
            ),
        ]
    );
    eventually(NEVER_MIRRORED, || node.mirrors(TEAM));
    let listed: Assignments = parsed(&rig.send(Method::GET, ASSIGNMENTS_PATH, None));
    assert_eq!(listed.revision, assigned.revision);
    let team = listed
        .assignments
        .iter()
        .find(|assignment| assignment.collection == TEAM)
        .unwrap();
    assert!(team.nodes.contains(&node.id), "{listed:?}");
    let allowed: BTreeMap<&str, bool> = listed
        .nodes
        .iter()
        .map(|listed| (listed.id.as_str(), listed.memory_allowed))
        .collect();
    assert_eq!(
        (allowed[node.id.as_str()], allowed[ungranted.id.as_str()]),
        (true, false)
    );

    assert_eq!(rig.assign(TEAM, &node.id, false), MemberOutcome::Removed);
    eventually(NEVER_REMOVED, || !node.mirrors(TEAM));
}

#[test]
fn the_hub_itself_holds_a_collection_as_self_until_it_stops_using_it() {
    let logs = capture_logs();
    let rig = sharing_hub();
    rig.hub_store(TEAM);
    let held_before = assigned_to(&rig, TEAM, SELF_NODE);

    let removed = rig.assign(TEAM, SELF_NODE, false);
    let again = rig.assign(TEAM, SELF_NODE, false);
    let held_hidden = assigned_to(&rig, TEAM, SELF_NODE);
    let listed_hidden = listed_json(&rig, ID_FIELD, TEAM)[USED_HERE_FIELD].clone();
    let every_space = SpaceContext::detached();
    let seen = visibility::visible(&rig.hub_state(), Path::new(SESSION_CWD), &every_space);
    let added = rig.assign(TEAM, SELF_NODE, true);

    assert_eq!(
        [removed, again, added],
        [
            MemberOutcome::Removed,
            MemberOutcome::Unchanged,
            MemberOutcome::Added
        ]
    );
    assert_eq!((held_before, held_hidden), (true, false));
    assert_eq!(listed_hidden, json!(false));
    assert!(
        seen.iter()
            .all(|meta| meta.scope != collection(TEAM).scope()),
        "{seen:?}"
    );
    assert!(assigned_to(&rig, TEAM, SELF_NODE));
    assert_eq!(
        listed_json(&rig, ID_FIELD, TEAM)[USED_HERE_FIELD],
        json!(true)
    );
    let text = logs.text();
    let audited: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(ASSIGNMENT_CHANGED))
        .collect();
    assert_eq!(audited.len(), 2, "{text}");
    assert!(
        audited
            .iter()
            .all(|line| line.contains(TEAM) && line.contains(SELF_NODE)),
        "{text}"
    );
}

#[test]
fn self_is_refused_for_what_the_hub_cannot_stop_using() {
    let rig = sharing_hub();
    fs::create_dir_all(
        rig.hub_state()
            .persistent_path()
            .join(PROJECTS_DIR)
            .join(PROJECT)
            .join(MEMORIES_DIR),
    )
    .unwrap();
    let local = listed(&rig, PROJECT_FIELD, PROJECT);
    NodeSync::open(rig.hub_state(), MIRRORED_FROM.to_owned())
        .unwrap()
        .adopt(&SharedMeta {
            revision: FIRST_REVISION,
            ..asked(TRAIL)
        })
        .unwrap();

    let answers = assigned(
        &rig,
        json!([
            { COLLECTION_FIELD: local.id, REMOVE_FIELD: [SELF_NODE] },
            { COLLECTION_FIELD: TRAIL, REMOVE_FIELD: [SELF_NODE] },
            { COLLECTION_FIELD: NO_SUCH_COLLECTION, REMOVE_FIELD: [SELF_NODE] },
        ]),
    );

    assert_eq!(
        answers,
        [
            (MemberOutcome::Refused, Some(MemberRefusal::LocalCollection)),
            (MemberOutcome::Refused, Some(MemberRefusal::Mirrored)),
            (
                MemberOutcome::Refused,
                Some(MemberRefusal::UnknownCollection)
            ),
        ]
    );
    assert!(assigned_to(&rig, TRAIL, SELF_NODE));
}

#[test]
fn self_at_a_stale_catalog_changes_nothing() {
    let rig = sharing_hub();
    rig.hub_store(TEAM);

    let stale = rig.matching(
        Method::POST,
        ASSIGNMENTS_PATH,
        STALE_REVISION,
        Some(json!({ CHANGES_FIELD: [{ COLLECTION_FIELD: TEAM, REMOVE_FIELD: [SELF_NODE] }] })),
    );

    refused(&stale, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    assert!(assigned_to(&rig, TEAM, SELF_NODE));
}

#[test]
fn flipping_self_moves_the_catalog_revision() {
    let rig = sharing_hub();
    rig.hub_store(TEAM);
    let read: Assignments = parsed(&rig.send(Method::GET, ASSIGNMENTS_PATH, None));
    let flip =
        |field: &str| json!({ CHANGES_FIELD: [{ COLLECTION_FIELD: TEAM, field: [SELF_NODE] }] });

    let hidden = rig.matching(
        Method::POST,
        ASSIGNMENTS_PATH,
        &read.revision,
        Some(flip(REMOVE_FIELD)),
    );
    let shown = rig.matching(
        Method::POST,
        ASSIGNMENTS_PATH,
        &read.revision,
        Some(flip(ADD_FIELD)),
    );

    assert_eq!(hidden.status, StatusCode::OK, "{}", hidden.body);
    refused(&shown, StatusCode::PRECONDITION_FAILED, STALE_KIND);
    assert!(!assigned_to(&rig, TEAM, SELF_NODE));
}

#[test]
fn a_collection_hidden_from_the_hub_still_reaches_its_nodes() {
    let rig = sharing_hub();
    let node = Node::paired(&rig);
    joined(&rig, &node, &[TEAM]);

    assert_eq!(rig.assign(TEAM, SELF_NODE, false), MemberOutcome::Removed);
    written(&rig.hub_store(TEAM), NAME, BODY);

    holds(&node, TEAM, NAME, Some(BODY));
    assert!(assigned_to(&rig, TEAM, &node.id));
    assert!(!assigned_to(&rig, TEAM, SELF_NODE));
}

#[test]
fn a_projects_own_memory_takes_notes_and_text_but_is_never_deleted() {
    let rig = sharing_hub();
    fs::create_dir_all(
        rig.hub_state()
            .persistent_path()
            .join(PROJECTS_DIR)
            .join(PROJECT)
            .join(MEMORIES_DIR),
    )
    .unwrap();
    let local = listed(&rig, PROJECT_FIELD, PROJECT);
    assert!(local.id.starts_with(LOCAL_PREFIX), "{}", local.id);
    let revision = local.meta.revision.to_string();
    let path = collection_path(&local.id);

    let note = creating(
        &rig,
        Method::PUT,
        &note_path(&local.id, NAME),
        json!({ BODY_FIELD: BODY }),
    );
    let sensitive = rig.matching(
        Method::PATCH,
        &path,
        &revision,
        Some(json!({ SENSITIVE_FIELD: true })),
    );
    let described = rig.matching(
        Method::PATCH,
        &path,
        &revision,
        Some(json!({ DESCRIPTION_FIELD: DESCRIPTION })),
    );
    let deleted = rig.matching(Method::DELETE, &path, &revision, None);

    assert_eq!(note.status, StatusCode::CREATED, "{}", note.body);
    let refusal = refused(&sensitive, StatusCode::UNPROCESSABLE_ENTITY, INVALID_KIND);
    assert_eq!(refusal[FIELD_FIELD], SENSITIVE_FIELD);
    assert_eq!(described.status, StatusCode::OK, "{}", described.body);
    refused(&deleted, StatusCode::CONFLICT, LOCAL_COLLECTION_KIND);
    let detail: CollectionDetail = parsed(&rig.send(Method::GET, &path, None));
    assert_eq!(detail.collection.meta.description, DESCRIPTION);
    assert_eq!(detail.notes.len(), 1);
}

#[test_case(false ; "locally_issued")]
#[test_case(true ; "already_synced")]
fn the_memory_target_list_contains_only_the_nodes_registered_projects(synced: bool) {
    let linked = managed(TestNode::local(Arc::default()));
    registered(&linked.rig);
    let state = StateDir::from_path(linked.node.root().canonicalize().unwrap());
    let database = SessionDatabase::open_state(&state.for_class(StateClass::Persistent)).unwrap();
    let registry = database.project_registry();
    let project = registry
        .create(PROJECT_NAME, ProjectKind::Git, LOCAL_NODE, synced)
        .unwrap();
    registry
        .update(
            project.id,
            ProjectEdit {
                name: None,
                description: Some(DESCRIPTION),
            },
            project.revision,
        )
        .unwrap();
    let alias = registry
        .create(TEAM, ProjectKind::Git, LOCAL_NODE, false)
        .unwrap();
    registry.merge(alias.id, project.id).unwrap();

    let listed = linked
        .rig
        .send(Method::GET, &linked.path(manage::PROJECTS_PATH), None);

    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert_eq!(
        parsed::<Value>(&listed),
        json!({PROJECTS_DIR: [{ ID_FIELD: project.id, NAME_FIELD: PROJECT_NAME, "description": DESCRIPTION, ALIASES_FIELD: [alias.id] }]})
    );
}

#[test]
fn the_managing_hub_edits_a_nodes_notes_but_not_what_a_mirrored_collection_says() {
    let linked = managed(TestNode::local(Arc::default()));
    let state = StateDir::from_path(linked.node.root().canonicalize().unwrap());
    NodeSync::open(state.clone(), MIRRORED_FROM.to_owned())
        .unwrap()
        .adopt(&SharedMeta {
            revision: FIRST_REVISION,
            ..asked(TEAM)
        })
        .unwrap();
    let detail_path = on_node(&linked, manage::COLLECTION_PATH);

    let detail = linked.rig.send(Method::GET, &detail_path, None);
    assert_eq!(detail.status, StatusCode::OK, "{}", detail.body);
    let detail: CollectionDetail = parsed(&detail);
    let changed = linked.rig.matching(
        Method::PATCH,
        &detail_path,
        &detail.collection.meta.revision.to_string(),
        Some(json!({ DESCRIPTION_FIELD: OTHER_DESCRIPTION })),
    );
    let note = creating(
        &linked.rig,
        Method::PUT,
        &on_node(&linked, manage::NOTE_PATH),
        json!({ BODY_FIELD: BODY }),
    );

    assert_eq!(
        detail.collection.mirrored_from.as_deref(),
        Some(MIRRORED_FROM)
    );
    refused(&changed, StatusCode::CONFLICT, READ_ONLY_KIND);
    assert_eq!(note.status, StatusCode::CREATED, "{}", note.body);
    let store = MemoryStore::global(&state, &collection(TEAM)).unwrap();
    assert_eq!(store.file(NAME).unwrap().as_deref(), Some(BODY));
}

#[test_case(true ; "write")]
#[test_case(false ; "read")]
fn a_hub_that_does_not_manage_the_node_never_reaches_its_memory(write: bool) {
    let linked = Linked::start(Arc::default());

    let reply = match write {
        true => creating(
            &linked.rig,
            Method::PUT,
            &on_node(&linked, manage::NOTE_PATH),
            json!({ BODY_FIELD: BODY }),
        ),
        false => linked
            .rig
            .send(Method::GET, &linked.path(manage::COLLECTIONS_PATH), None),
    };

    refused(&reply, StatusCode::FORBIDDEN, NOT_MANAGING_KIND);
}
