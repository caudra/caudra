//! Changing which of the hub's provider accounts and model endpoints many nodes may
//! use in one save: one revision for every node, what each node got, and
//! what a removal takes with it.

use std::env;
use std::fs;
use std::slice;
use std::sync::{Arc, Barrier};
use std::thread;

use caudra_config::embeddings::{EmbeddingEndpointDef, EmbeddingProtocol};
use caudra_config::providers::{PROVIDERS_FILE, ProvidersFile};
use caudra_link::control::{LeaseOutcome, REFUSED_TAKEN};
use caudra_providers::provider_accounts::hub::HubLeases;
use caudra_storage::auth::save_embedding_credentials;
use caudra_storage::paths::config_dir_path;
use http::header::IF_MATCH;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::hub_provider_accounts::{
    ACCESS, DEFINED, DEFINED_URL, HUB_FILE, KEY, KEY_PROVIDER, KEYLESS_PROVIDER_ACCOUNT, REFRESH,
    SPARE, SUBSCRIPTION_PROVIDER, WORK, add_provider, etag, hub_id, key, leased, leases, manage,
    managed, put, read, store, vault, work, work_name,
};
use super::{KIND_FIELD, Rig, TestNode, eventually, link_hub, now_ms};
use crate::instance::SERVE_DIRECTORY;
use crate::link::LinkHub;
use crate::link::hub_assignments::{MAX_NAME_BYTES, MAX_TARGETS, TOO_LONG, TOO_MANY_TARGETS};
use crate::link::hub_provider_accounts::{LEASE_NOT_ASSIGNED, Pause, lend, tenures};
use crate::test_logs::capture_logs;
use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, in_own_config};

const PATH: &str = "/api/hub-assignments";
const STALE_REVISION: &str = "\"41\"";
const REVISION_FIELD: &str = "revision";
const RESULTS_FIELD: &str = "results";
const NODES_FIELD: &str = "nodes";
pub(super) const ASSIGNED: &str = "assigned";
const ALREADY_ASSIGNED: &str = "already_assigned";
pub(super) const REMOVED: &str = "removed";
const NOT_ASSIGNED: &str = "not_assigned";
pub(super) const REFUSED: &str = "refused";
const NOT_MANAGING: &str = "not_managing";
const UNKNOWN_NODE: &str = "unknown_node";
const UNKNOWN_PROVIDER_ACCOUNT: &str = "unknown_provider_account";
const NODE_REFUSED: &str = "node_refused";
const INVALID_BODY: &str = "invalid_body";
const NOBODY: &str = "no-such-node";
const MISSING_PROVIDER_ACCOUNT: &str = "missing";
const PROVIDER_ACCOUNT_LINE: &str = "changed which hub provider accounts a node may use";
const ENDPOINT_LINE: &str = "changed which hub model endpoints a node may use";
const NEVER_WITHDRAWN: &str = "the hub never withdrew the node's lease";
const NEVER_LEASED: &str = "the hub never granted the node a lease";
const NEVER_REFUSED: &str = "the hub never heard the node refuse its provider";
const KEYLESS_TEST: &str = "link::tests::hub_assignments::a_keyless_assignment_stays_keyless_and_a_known_refusal_is_answered";
const ENDPOINT_TEST: &str =
    "link::tests::hub_assignments::an_endpoint_lent_without_its_key_stays_keyless";
const EMBEDDING: &str = "bulk-embed";
const EMBEDDING_URL: &str = "https://bulk-embed.example.com/v1";
const EMBEDDING_MODEL: &str = "bulk-1";
const EMBEDDING_KEY: &str = "sk-canary-bulk-embedding-key";
const EMBEDDINGS: &str = "embeddings";
const ERROR_FIELD: &str = "error";
const KEYLESS_FIELD: &str = "keyless";
const KEYLESS_AUDITED: &str = "keyless=true";
const REMOVAL_TEST: &str = "link::tests::hub_assignments::a_removal_reads_nothing_the_hub_offers";
const UNREADABLE_PROVIDERS: &str = "[providers.broken\n";
const UNREADABLE_STORE: &str = "{";

pub(super) fn assignments(rig: &Rig) -> Reply {
    let reply = rig.send(Method::GET, PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply
}

pub(super) fn change(rig: &Rig, revision: Option<&str>, changes: Value) -> Reply {
    rig.hub.send(Method::POST, PATH, |request| {
        let request = request
            .bearer_auth(&rig.token)
            .json(&json!({ "changes": changes }));
        match revision {
            Some(revision) => request.header(IF_MATCH, revision),
            None => request,
        }
    })
}

/// Sends `changes` at the revision the hub's assignments are at now.
pub(super) fn change_now(rig: &Rig, changes: Value) -> Reply {
    let reply = change(rig, Some(&etag(&assignments(rig))), changes);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    reply
}

pub(super) fn body(reply: &Reply) -> Value {
    serde_json::from_str(&reply.body).unwrap()
}

fn revision(reply: &Reply) -> u64 {
    body(reply)[REVISION_FIELD]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

/// Each node a change named, what it did there, and why it refused.
pub(super) fn outcomes(reply: &Reply) -> Vec<(String, String, Option<String>)> {
    body(reply)[RESULTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| {
            (
                result["node"].as_str().unwrap().to_owned(),
                result["outcome"].as_str().unwrap().to_owned(),
                result["code"].as_str().map(str::to_owned),
            )
        })
        .collect()
}

pub(super) fn holding(reply: &Reply, node: &str) -> Value {
    body(reply)[NODES_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|holding| holding["node"] == node)
        .cloned()
        .unwrap()
}

fn provider_account(provider: &str, provider_account: &str) -> Value {
    json!({ "kind": "provider_account", "provider": provider, "provider_account": provider_account })
}

fn keyless(provider: &str, provider_account: &str) -> Value {
    json!({ "kind": "provider_account", "provider": provider, "provider_account": provider_account, "keyless": true })
}

fn embedding(keyless: bool) -> Value {
    json!({ "kind": "endpoint", "class": EMBEDDINGS, "name": EMBEDDING, "keyless": keyless })
}

pub(super) fn nodes(ids: &[&str]) -> Value {
    ids.iter().map(|id| json!({ "node": id })).collect()
}

pub(super) fn outcome(
    node: &str,
    outcome: &str,
    code: Option<&str>,
) -> (String, String, Option<String>) {
    (node.to_owned(), outcome.to_owned(), code.map(str::to_owned))
}

/// The nodes that hold a lease of a hub provider account now.
fn borrowers(links: &LinkHub) -> Vec<String> {
    links
        .hub_provider_accounts
        .borrowed(&tenures(links).unwrap(), now_ms())
        .into_keys()
        .collect()
}

fn give_work(rig: &Rig, node: &str) -> Reply {
    change_now(
        rig,
        json!([{ "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "add": nodes(&[node]) }]),
    )
}

fn take_work(rig: &Rig, node: &str) -> Reply {
    change_now(
        rig,
        json!([{ "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "remove": nodes(&[node]) }]),
    )
}

/// Holds the next save or lease at `at` until the test passes the barrier
/// twice: once to know it is held, once to let it go.
pub(super) fn hold(links: &LinkHub, at: Pause) -> Arc<Barrier> {
    let barrier = Arc::new(Barrier::new(2));
    let held = Arc::clone(&barrier);
    links.hub_provider_accounts.pause_once(at, move || {
        held.wait();
        held.wait();
    });
    barrier
}

/// A removal moves its node on before a later change gives the provider account
/// back, so the earlier removal never drops the lease the later change let
/// the node take.
#[test]
fn a_removal_settles_before_a_later_change_gives_the_provider_account_back() {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    give_work(&linked.rig, &linked.id);
    let saved = hold(&links, Pause::Saved);

    thread::scope(|scope| {
        let removal = scope.spawn(|| take_work(&linked.rig, &linked.id));
        saved.wait();
        let given_back = scope.spawn(|| {
            give_work(&linked.rig, &linked.id);
            lend(&links, &linked.id, SUBSCRIPTION_PROVIDER, WORK, None, None)
        });
        saved.wait();
        removal.join().unwrap();
        let lent = given_back.join().unwrap();
        assert!(matches!(lent, LeaseOutcome::Granted { .. }), "{lent:?}");
    });

    assert_eq!(borrowers(&links), slice::from_ref(&linked.id));
}

/// A lease made while its provider account is taken off the node is withheld and
/// never noted as granted.
#[test]
fn a_lease_made_while_its_provider_account_is_taken_off_is_withheld() {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    give_work(&linked.rig, &linked.id);
    let granting = hold(&links, Pause::Granting);

    thread::scope(|scope| {
        let lease =
            scope.spawn(|| lend(&links, &linked.id, SUBSCRIPTION_PROVIDER, WORK, None, None));
        granting.wait();
        take_work(&linked.rig, &linked.id);
        granting.wait();
        assert_eq!(
            lease.join().unwrap(),
            LeaseOutcome::Refused {
                code: LEASE_NOT_ASSIGNED.to_owned()
            }
        );
    });

    assert!(borrowers(&links).is_empty());
}

/// A change that found the node paired before a removal took its turn
/// saves first, and the removal takes it back, so the node, paired again,
/// holds nothing it held before.
#[test]
fn an_assignment_checked_before_a_removal_is_gone_once_the_node_pairs_again() {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let tenure = tenures(&links).unwrap()[&linked.id].clone();
    let checked = hold(&links, Pause::Checked);
    let removing = hold(&links, Pause::Removing);

    let removed = thread::scope(|scope| {
        let giving = scope.spawn(|| give_work(&linked.rig, &linked.id));
        checked.wait();
        let removal = scope.spawn(|| linked.rig.remove(&linked.id));
        removing.wait();
        removing.wait();
        checked.wait();
        giving.join().unwrap();
        removal.join().unwrap()
    });
    linked.node.ended(linked.open);
    let _open = linked.node.pair(&linked.rig.invite()).unwrap();

    assert_eq!(removed, StatusCode::NO_CONTENT);
    let (_, assigned) = links
        .hub_provider_accounts
        .assigned(&linked.id, Some(&tenure))
        .unwrap();
    assert!(assigned.is_empty(), "{assigned:?}");
}

/// A removal that cannot take back what the node was lent answers so and
/// stays pending on disk: no invitation pairs the node until the hub, here
/// on its next start, took it back.
#[test]
fn a_removal_that_cannot_take_back_the_provider_accounts_pairs_nobody_until_it_can() {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    give_work(&linked.rig, &linked.id);
    let tenure = tenures(&links).unwrap()[&linked.id].clone();
    let state = linked
        .rig
        .hub
        .state_dir
        .persistent_path()
        .canonicalize()
        .unwrap();
    let file = state.join(SERVE_DIRECTORY).join(HUB_FILE);
    let kept = fs::read(&file).unwrap();
    fs::write(&file, UNREADABLE_STORE).unwrap();

    let failed = linked.rig.remove(&linked.id);
    linked.node.ended(linked.open);
    let refused = linked.node.pair(&linked.rig.invite()).err();
    fs::write(&file, kept).unwrap();
    drop(link_hub(&state));
    let paired = linked.node.pair(&linked.rig.invite());

    assert_eq!(failed, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(refused.is_some());
    assert!(paired.is_ok(), "{:?}", paired.err());
    let (_, assigned) = links
        .hub_provider_accounts
        .assigned(&linked.id, Some(&tenure))
        .unwrap();
    assert!(assigned.is_empty(), "{assigned:?}");
}

/// One change gives two nodes a provider account in one save, beside what one of
/// them held, audits one line per node, and never shows or logs a secret.
#[test]
fn one_change_gives_many_nodes_a_provider_account_in_one_save_and_keeps_their_others() {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    let second = TestNode::local(Arc::default());
    let open = second.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &second, &open);
    let listed = read(&linked.rig, &linked.id);
    let spare = json!([{ "provider": KEY_PROVIDER, "provider_account": SPARE }]);
    assert_eq!(
        put(&linked.rig, &linked.id, Some(&etag(&listed)), spare).status,
        StatusCode::OK
    );
    let before = assignments(&linked.rig);
    let logs = capture_logs();

    let changed = change(
        &linked.rig,
        Some(&etag(&before)),
        json!([{ "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "add": nodes(&[&linked.id, &second.id()]) }]),
    );

    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(
        outcomes(&changed),
        [
            outcome(&linked.id, ASSIGNED, None),
            outcome(&second.id(), ASSIGNED, None)
        ]
    );
    assert_eq!(revision(&changed), revision(&before) + 1);
    assert_eq!(
        holding(&changed, &linked.id)["provider_accounts"],
        json!([
            { "provider": SUBSCRIPTION_PROVIDER, "provider_account": WORK },
            { "provider": KEY_PROVIDER, "provider_account": SPARE },
        ])
    );
    assert_eq!(holding(&changed, &second.id())["provider_accounts"], work());
    let text = logs.text();
    let audited: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(PROVIDER_ACCOUNT_LINE))
        .collect();
    assert_eq!(audited.len(), 2, "{text}");
    for (line, node) in audited.iter().zip([&linked.id, &second.id()]) {
        assert!(line.contains(node.as_str()), "{line}");
    }
    for secret in [ACCESS, REFRESH, KEY] {
        assert!(!text.contains(secret), "{secret} in the log");
        assert!(
            !changed.body.contains(secret),
            "{secret} in {}",
            changed.body
        );
    }
}

#[test_case(None, StatusCode::PRECONDITION_REQUIRED, "revision_required" ; "without_a_revision")]
#[test_case(Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, "stale_revision" ; "at_a_stale_revision")]
fn a_change_at_another_revision_saves_nothing(
    revision: Option<&str>,
    status: StatusCode,
    kind: &str,
) {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);

    let refused = change(
        &linked.rig,
        revision,
        json!([{ "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "add": nodes(&[&linked.id]) }]),
    );

    assert_eq!(refused.status, status, "{}", refused.body);
    assert_eq!(body(&refused)[KIND_FIELD], kind);
    assert_eq!(
        holding(&assignments(&linked.rig), &linked.id)["provider_accounts"],
        json!([])
    );
}

/// Each node named gets its own outcome, and a change that changes nothing
/// keeps the revision.
#[test]
fn each_node_gets_its_own_outcome() {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    let unmanaged = TestNode::local(Arc::default());
    let _open = unmanaged.pair(&linked.rig.invite()).unwrap();
    let listed = read(&linked.rig, &linked.id);
    assert_eq!(
        put(&linked.rig, &linked.id, Some(&etag(&listed)), work()).status,
        StatusCode::OK
    );
    let before = assignments(&linked.rig);

    let changed = change_now(
        &linked.rig,
        json!([
            { "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "add": nodes(&[&linked.id, &unmanaged.id(), NOBODY]) },
            { "resource": provider_account(KEY_PROVIDER, SPARE), "remove": nodes(&[&linked.id, &unmanaged.id()]) },
            { "resource": provider_account(KEY_PROVIDER, MISSING_PROVIDER_ACCOUNT), "add": nodes(&[&linked.id]) },
        ]),
    );

    assert_eq!(
        outcomes(&changed),
        [
            outcome(&linked.id, ALREADY_ASSIGNED, None),
            outcome(&unmanaged.id(), REFUSED, Some(NOT_MANAGING)),
            outcome(NOBODY, REFUSED, Some(UNKNOWN_NODE)),
            outcome(&linked.id, NOT_ASSIGNED, None),
            outcome(&unmanaged.id(), NOT_ASSIGNED, None),
            outcome(&linked.id, REFUSED, Some(UNKNOWN_PROVIDER_ACCOUNT)),
        ]
    );
    assert_eq!(revision(&changed), revision(&before));
    assert_eq!(holding(&changed, &unmanaged.id())["managed"], false);
}

#[test_case(json!([]) ; "no_change")]
#[test_case(json!([{ "resource": { "kind": "provider_account", "provider": WORK, "provider_account": WORK }, "add": [{ "node": NOBODY }], "remove": [{ "node": NOBODY }] }]) ; "a_node_added_and_removed")]
#[test_case(json!([{ "resource": { "kind": "provider_account", "provider": WORK, "provider_account": WORK } }, { "resource": { "kind": "provider_account", "provider": WORK, "provider_account": WORK } }]) ; "a_resource_twice")]
#[test_case(json!([{ "resource": embedding(true), "add": [{ "node": NOBODY }] }, { "resource": embedding(false), "remove": [{ "node": WORK }] }]) ; "an_endpoint_with_and_without_its_key")]
#[test_case(json!([{ "resource": embedding(false), "add": [{ "node": NOBODY }, { "node": NOBODY }] }]) ; "a_node_added_twice")]
#[test_case(json!([{ "resource": embedding(false), "remove": [{ "node": NOBODY }, { "node": NOBODY }] }]) ; "a_node_removed_twice")]
#[test_case(json!([{ "resource": { "kind": "provider_account", "provider": WORK, "provider_account": WORK }, "add": [{ "label": WORK }] }]) ; "a_target_this_hub_does_not_know")]
fn a_change_the_hub_cannot_read_is_refused(changes: Value) {
    let rig = Rig::start();

    let refused = change(&rig, Some(&etag(&assignments(&rig))), changes);

    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(body(&refused)[KIND_FIELD], INVALID_BODY);
}

/// A change past a bound is refused whole, and the answer names the bound.
#[test_case(json!([{ "resource": provider_account(&"p".repeat(MAX_NAME_BYTES + 1), WORK), "add": nodes(&[NOBODY]) }]), TOO_LONG ; "a_long_provider")]
#[test_case(json!([{ "resource": { "kind": "endpoint", "class": EMBEDDINGS, "name": "e".repeat(MAX_NAME_BYTES + 1) }, "remove": nodes(&[NOBODY]) }]), TOO_LONG ; "a_long_endpoint_name")]
#[test_case(json!([{ "resource": { "kind": "mcp", "name": "m".repeat(MAX_NAME_BYTES + 1) }, "add": nodes(&[NOBODY]) }]), TOO_LONG ; "a_long_mcp_server_name")]
#[test_case(json!([{ "resource": provider_account(KEY_PROVIDER, SPARE), "remove": nodes(&[&"n".repeat(MAX_NAME_BYTES + 1)]) }]), TOO_LONG ; "a_long_node_id")]
#[test_case(json!([{ "resource": provider_account(KEY_PROVIDER, SPARE), "remove": (0..=MAX_TARGETS).map(|index| json!({ "node": index.to_string() })).collect::<Value>() }]), TOO_MANY_TARGETS ; "too_many_nodes")]
fn a_change_past_a_bound_names_it(changes: Value, error: &str) {
    let rig = Rig::start();

    let refused = change(&rig, Some(&etag(&assignments(&rig))), changes);

    assert_eq!(refused.status, StatusCode::BAD_REQUEST, "{}", refused.body);
    assert_eq!(body(&refused)[KIND_FIELD], INVALID_BODY);
    assert_eq!(body(&refused)[ERROR_FIELD], error);
}

/// A change that only takes resources off reads nothing the hub offers, so
/// a `providers.toml` the hub cannot read stops additions alone.
#[test]
fn a_removal_reads_nothing_the_hub_offers() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(REMOVAL_TEST, &[]);
        return;
    }
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    give_work(&linked.rig, &linked.id);
    let config = config_dir_path().unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join(PROVIDERS_FILE), UNREADABLE_PROVIDERS).unwrap();

    let taken = take_work(&linked.rig, &linked.id);
    let given = change(
        &linked.rig,
        Some(&etag(&taken)),
        json!([{ "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "add": nodes(&[&linked.id]) }]),
    );

    assert_eq!(outcomes(&taken), [outcome(&linked.id, REMOVED, None)]);
    assert_eq!(holding(&taken, &linked.id)["provider_accounts"], json!([]));
    assert_eq!(
        given.status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{}",
        given.body
    );
    println!("{OWN_CONFIG_DONE}");
}

/// Taking a provider account off one node withdraws its lease and forgets its
/// grant, while another node keeps the provider account.
#[test]
fn taking_a_provider_account_off_one_node_withdraws_its_lease_and_keeps_the_others() {
    let linked = leased();
    let second = TestNode::local(Arc::default());
    let open = second.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &second, &open);
    change_now(
        &linked.rig,
        json!([{ "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "add": nodes(&[&second.id()]) }]),
    );
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    eventually(NEVER_LEASED, || borrowers(&links) == [linked.id.clone()]);

    let changed = take_work(&linked.rig, &linked.id);

    assert_eq!(outcomes(&changed), [outcome(&linked.id, REMOVED, None)]);
    assert!(borrowers(&links).is_empty());
    assert_eq!(holding(&changed, &second.id())["provider_accounts"], work());
    let (leases, hub) = (leases(&linked), hub_id(&linked));
    eventually(NEVER_WITHDRAWN, || {
        leases
            .held(&hub, SUBSCRIPTION_PROVIDER, &work_name())
            .is_none()
    });
}

/// A keyless custom provider given in bulk stays keyless after the hub
/// stores a key under its name and other changes reach the node, and a
/// provider the node already refused is refused for it with the node's
/// code. This node shares the hub's `providers.toml`, so it refuses the
/// provider's slug as its own.
#[test]
fn a_keyless_assignment_stays_keyless_and_a_known_refusal_is_answered() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(KEYLESS_TEST, &[]);
        return;
    }
    let linked = managed(TestNode::local(Arc::default()).with_store());
    vault(&linked.rig);
    assert_eq!(
        add_provider(&linked.rig, DEFINED_URL).status,
        StatusCode::CREATED
    );
    let given = change_now(
        &linked.rig,
        json!([{ "resource": keyless(DEFINED, KEYLESS_PROVIDER_ACCOUNT), "add": nodes(&[&linked.id]) }]),
    );
    assert_eq!(outcomes(&given), [outcome(&linked.id, ASSIGNED, None)]);
    eventually(NEVER_REFUSED, || {
        holding(&assignments(&linked.rig), &linked.id)["refused"]
            == json!([{ "slug": DEFINED, "code": REFUSED_TAKEN }])
    });
    store(&linked.rig, DEFINED, KEYLESS_PROVIDER_ACCOUNT, key(KEY));

    let changed = change_now(
        &linked.rig,
        json!([
            { "resource": provider_account(SUBSCRIPTION_PROVIDER, WORK), "add": nodes(&[&linked.id]) },
            { "resource": provider_account(DEFINED, KEYLESS_PROVIDER_ACCOUNT), "add": nodes(&[&linked.id]) },
            { "resource": keyless(DEFINED, KEYLESS_PROVIDER_ACCOUNT), "add": nodes(&[&linked.id]) },
        ]),
    );

    assert_eq!(
        outcomes(&changed),
        [
            outcome(&linked.id, ASSIGNED, None),
            outcome(&linked.id, REFUSED, Some(NODE_REFUSED)),
            outcome(&linked.id, ALREADY_ASSIGNED, None),
        ]
    );
    assert_eq!(body(&changed)[RESULTS_FIELD][1]["reason"], REFUSED_TAKEN);
    assert_eq!(
        holding(&changed, &linked.id)["provider_accounts"],
        json!([
            { "provider": SUBSCRIPTION_PROVIDER, "provider_account": WORK },
            { "provider": DEFINED, "provider_account": KEYLESS_PROVIDER_ACCOUNT, "keyless": true },
        ])
    );
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    assert_eq!(
        lend(
            &links,
            &linked.id,
            DEFINED,
            KEYLESS_PROVIDER_ACCOUNT,
            None,
            None
        ),
        LeaseOutcome::Refused {
            code: LEASE_NOT_ASSIGNED.to_owned()
        }
    );
    println!("{OWN_CONFIG_DONE}");
}

/// An endpoint given without its key stays so once the hub saves a key
/// for it, whichever way a later change names it, until it is taken off,
/// and each answer and audit line says it is held without its key.
#[test]
fn an_endpoint_lent_without_its_key_stays_keyless() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(ENDPOINT_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    let linked = managed(TestNode::local(Arc::default()));
    let mut file = ProvidersFile::load().unwrap();
    let definition = EmbeddingEndpointDef {
        protocol: EmbeddingProtocol::OpenAI,
        base_url: EMBEDDING_URL.to_owned(),
        model: EMBEDDING_MODEL.to_owned(),
        dimensions: None,
        api_key_env: None,
        api_key: None,
        allow_http: None,
        usage_provider: None,
    };
    file.upsert_endpoint(EMBEDDING, &definition).unwrap();
    file.save().unwrap();
    let given = change_now(
        &linked.rig,
        json!([{ "resource": embedding(true), "add": nodes(&[&linked.id]) }]),
    );
    save_embedding_credentials(&linked.rig.hub.state_dir, EMBEDDING, EMBEDDING_KEY).unwrap();

    let keyed = change_now(
        &linked.rig,
        json!([{ "resource": embedding(false), "add": nodes(&[&linked.id]) }]),
    );
    let taken = change_now(
        &linked.rig,
        json!([{ "resource": embedding(false), "remove": nodes(&[&linked.id]) }]),
    );

    assert_eq!(outcomes(&given), [outcome(&linked.id, ASSIGNED, None)]);
    assert_eq!(
        outcomes(&keyed),
        [outcome(&linked.id, ALREADY_ASSIGNED, None)]
    );
    assert_eq!(
        holding(&keyed, &linked.id)["endpoints"],
        json!([{ "class": EMBEDDINGS, "name": EMBEDDING, "keyless": true }])
    );
    assert_eq!(outcomes(&taken), [outcome(&linked.id, REMOVED, None)]);
    assert_eq!(holding(&taken, &linked.id)["endpoints"], json!([]));
    for answered in [&given, &keyed, &taken] {
        assert_eq!(body(answered)[RESULTS_FIELD][0][KEYLESS_FIELD], true);
    }
    let text = logs.text();
    let audited: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(ENDPOINT_LINE))
        .collect();
    assert_eq!(audited.len(), 2, "{text}");
    assert!(
        audited.iter().all(|line| line.contains(KEYLESS_AUDITED)),
        "{text}"
    );
    for secret in [EMBEDDING_KEY, EMBEDDING_URL] {
        assert!(!text.contains(secret), "{secret} in the log");
    }
    println!("{OWN_CONFIG_DONE}");
}
