//! Which of the hub's decision and embedding endpoints a node may use: the
//! hub's own list, what it lends over the link, and no key or secret-bearing
//! definition in any answer, log line, or message.

use std::env;
use std::fs;
use std::sync::Arc;

use caudra_config::decisions::{COPILOT_BASE_URL, DecisionEndpointDef, DecisionProtocol};
use caudra_config::embeddings::{EmbeddingEndpointDef, EmbeddingProtocol};
use caudra_config::providers::{PROVIDERS_FILE, ProvidersFile};
use caudra_link::Management;
use caudra_link::control::{
    HUB_ENDPOINT_VERSION, HubEndpoint, LeaseGrant, LeaseOutcome, LeaseResource,
    Message as ControlMessage, ModelClass, REFUSED_BASE_URL, REFUSED_NAME_TAKEN,
    REFUSED_STALE_DEFINITION,
};
use caudra_providers::provider_accounts::hub::key_digest;
use caudra_storage::active_endpoint::lock_endpoints;
use caudra_storage::auth::save_decision_credentials;
use caudra_storage::paths::config_dir_path;
use caudra_storage::provider_accounts::lock_provider_account_edits;
use http::header::IF_MATCH;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{KIND_FIELD, Linked, Rig, TestNode, eventually};
use crate::link::hub_endpoints::{KEY_UNSET_KIND, SIGNS_IN_KIND};
use crate::link::hub_leases::own_endpoint_names;
use crate::link::hub_provider_accounts::{
    EDIT_UNDER_WAY, Failure, LEASE_NOT_ASSIGNED, LEASE_NOT_MANAGING, Lending, lend, lent_to,
};
use crate::link::hub_providers::REFERENCE_KIND;
use crate::link::lending_changes;
use crate::test_logs::capture_logs;
use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, in_own_config};

const LENT_TEST: &str =
    "link::tests::hub_endpoints::a_hub_lends_its_model_endpoints_by_name_and_never_a_secret";
const FLEET_PATH: &str = "/api/hub-models";
const KEYED: &str = "tunnel";
const RENAMED_KEYED: &str = "bore";
const ENDPOINT_ORIGIN: &str = "endpoint-origin";
const OTHER_ENDPOINT_ORIGIN: &str = "other-endpoint-origin";
const KEYED_URL: &str = "https://models.example.com/v1";
const KEYLESS: &str = "local";
const KEYLESS_URL: &str = "https://embed.example.com/v1";
const MODEL: &str = "jev-1";
const KEY: &str = "sk-canary-endpoint-key";
const MOVED_URL: &str = "https://moved.example.com/v1";
const MOVED_KEY: &str = "sk-canary-moved-endpoint-key";
const CANARY_ENV: &str = "CAUDRA_TEST_ENDPOINT_CANARY";
const CANARY: &str = "sk-canary-endpoint-path";
const QUERY_CANARY: &str = "sk-canary-endpoint-query";
const KEY_ENV: &str = "CAUDRA_TEST_ENDPOINT_KEY";
const ENV_CANARY: &str = "sk-canary-endpoint-env";
const UNLENDABLE: [(&str, DecisionProtocol, &str, &str); 3] = [
    (
        "refgw",
        DecisionProtocol::TypeSafe,
        "https://gw.example.com/{env:CAUDRA_TEST_ENDPOINT_CANARY}/v1",
        REFERENCE_KIND,
    ),
    (
        "querygw",
        DecisionProtocol::TypeSafe,
        "https://gw.example.com/v1?key=sk-canary-endpoint-query",
        REFUSED_BASE_URL,
    ),
    (
        "copilot",
        DecisionProtocol::Copilot,
        COPILOT_BASE_URL,
        SIGNS_IN_KIND,
    ),
];
const ENV_KEYED: &str = "envkey";
const UNSET_KEYED: &str = "unsetkey";
const UNSET_KEY_ENV: &str = "CAUDRA_TEST_ENDPOINT_KEY_UNSET";
const ENV_KEY_TEST: &str =
    "link::tests::hub_endpoints::an_endpoint_key_from_a_hub_variable_is_lent_as_the_hub_reads_it";
const ENDPOINTS_FIELD: &str = "endpoints";
const REFUSED_FIELD: &str = "refused";
const REVISION_FIELD: &str = "revision";
const LENT_LINE: &str = "lent a hub model endpoint to a node";
const WITHDREW_LINE: &str = "withdrew a hub model endpoint from a node";
const NEVER_REFUSED: &str = "the hub never showed the node's refusal";
const NEVER_MANAGED: &str = "the hub never heard it no longer manages the node";
const MALFORMED_TEST: &str =
    "link::tests::hub_endpoints::a_malformed_providers_file_is_logged_by_path_and_kind_alone";
const MALFORMED_CANARY: &str = "sk-canary-malformed-line";
const MALFORMED: &str = "[decisions.leak]\nprotocol = \"openai\"\nbase_url = \"https://user:sk-canary-malformed-line@models.example.com/v1\n";
const INVALID_KIND: &str = "invalid";
const KEYLESS_TEST: &str =
    "link::tests::hub_endpoints::a_keyless_assignment_stays_keyless_when_the_hub_adds_a_key";
const KEYLESS_DECISION: &str = "lone";
const SPARE_DECISION: &str = "spare";

fn path(id: &str) -> String {
    format!("/api/nodes/{id}/hub-models")
}

fn read(rig: &Rig, id: &str) -> Reply {
    rig.hub.send(Method::GET, &path(id), |request| {
        request.bearer_auth(&rig.token)
    })
}

fn put(rig: &Rig, id: &str, revision: &str, assigned: Value) -> Reply {
    rig.hub.send(Method::PUT, &path(id), |request| {
        request
            .bearer_auth(&rig.token)
            .header(IF_MATCH, revision)
            .json(&json!({ "assigned": assigned }))
    })
}

fn etag(reply: &Reply) -> String {
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    format!("\"{}\"", body[REVISION_FIELD].as_str().unwrap())
}

fn definition_of(lending: &Lending, name: &str) -> String {
    lending
        .endpoints
        .iter()
        .find(|endpoint| endpoint.name == name)
        .unwrap()
        .digest()
}

fn refused_with(code: &str) -> LeaseOutcome {
    LeaseOutcome::Refused {
        code: code.to_owned(),
    }
}

/// Moves the keyed endpoint to another address with another key, as a hub
/// user does in one edit.
fn move_keyed(rig: &Rig) {
    let mut file = ProvidersFile::load().unwrap();
    let moved = DecisionEndpointDef {
        protocol: DecisionProtocol::OpenAI,
        base_url: MOVED_URL.to_owned(),
        model: Some(MODEL.to_owned()),
        api_key_env: None,
        api_key: None,
        allow_http: None,
        images: None,
        usage_provider: None,
    };
    file.upsert_endpoint(KEYED, &moved).unwrap();
    file.save().unwrap();
    save_decision_credentials(&rig.hub.state_dir, KEYED, MOVED_KEY).unwrap();
}

fn listed<'a>(page: &'a Value, name: &str) -> &'a Value {
    page[ENDPOINTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|endpoint| endpoint["name"] == name)
        .unwrap()
}

/// Writes the hub's endpoints: a keyed decision endpoint, a keyless
/// embedding endpoint, and decision endpoints that may not leave the hub,
/// as a base URL reads a variable or carries a secret, or the key comes
/// from a variable.
fn write_endpoints(rig: &Rig) {
    let mut file = ProvidersFile::load().unwrap();
    let keyed = DecisionEndpointDef {
        protocol: DecisionProtocol::OpenAI,
        base_url: KEYED_URL.to_owned(),
        model: Some(MODEL.to_owned()),
        api_key_env: None,
        api_key: None,
        allow_http: None,
        images: None,
        usage_provider: None,
    };
    let keyless = EmbeddingEndpointDef {
        protocol: EmbeddingProtocol::OpenAI,
        base_url: KEYLESS_URL.to_owned(),
        model: MODEL.to_owned(),
        dimensions: None,
        api_key_env: None,
        api_key: None,
        allow_http: None,
        usage_provider: None,
    };
    file.upsert_endpoint(KEYED, &keyed).unwrap();
    file.upsert_endpoint(KEYLESS, &keyless).unwrap();
    file.save().unwrap();
    save_decision_credentials(&rig.hub.state_dir, KEYED, KEY).unwrap();
    let path = config_dir_path().unwrap().join(PROVIDERS_FILE);
    let mut written = fs::read_to_string(&path).unwrap();
    for (name, protocol, base_url, _) in UNLENDABLE {
        let def = DecisionEndpointDef {
            protocol,
            base_url: base_url.to_owned(),
            ..keyed.clone()
        };
        written.push_str(&format!("\n{}", def.to_table(name)));
    }
    fs::write(&path, written).unwrap();
}

/// The hub lists every endpoint of its own, each that may not leave it as
/// not lendable with why and without its address, lends the keyed one's
/// key and the keyless one's definition by name, writes an audit line per
/// change, and shows the node's refusal of a name the node's own endpoint
/// uses: this node shares the hub's `providers.toml`. No key, variable or
/// secret-bearing address reaches an answer, log line, or message, and
/// handing management away ends the lending.
#[test]
fn a_hub_lends_its_model_endpoints_by_name_and_never_a_secret() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(LENT_TEST, &[(CANARY_ENV, CANARY), (KEY_ENV, ENV_CANARY)]);
        return;
    }
    let logs = capture_logs();
    let linked = Linked::start_with(TestNode::local(Arc::default()).with_store());
    super::hub_provider_accounts::manage(&linked.rig, &linked.node, &linked.open);
    write_endpoints(&linked.rig);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());

    let fleet: Value =
        serde_json::from_str(&linked.rig.send(Method::GET, FLEET_PATH, None).body).unwrap();
    let before = read(&linked.rig, &linked.id);
    let refused = put(
        &linked.rig,
        &linked.id,
        &etag(&before),
        json!([{ "class": "decisions", "name": "refgw" }]),
    );
    let given = put(
        &linked.rig,
        &linked.id,
        &etag(&before),
        json!([
            { "class": "decisions", "name": KEYED },
            { "class": "embeddings", "name": KEYLESS, "keyless": true },
        ]),
    );
    let Ok(lending) = lent_to(&links, &linked.id) else {
        panic!("the hub could not say what it lends");
    };
    let definition = definition_of(&lending, KEYED);
    let keyed = lend(
        &links,
        &linked.id,
        ModelClass::Decisions.as_str(),
        KEYED,
        None,
        Some(&definition),
    );
    let keyless = lend(
        &links,
        &linked.id,
        ModelClass::Embeddings.as_str(),
        KEYLESS,
        None,
        Some(&definition_of(&lending, KEYLESS)),
    );
    let unnamed = lend(
        &links,
        &linked.id,
        ModelClass::Decisions.as_str(),
        KEYED,
        None,
        None,
    );

    for (name, _, _, kind) in UNLENDABLE {
        let row = listed(&fleet, name);
        assert_eq!(row["lendable"], false, "{row}");
        assert_eq!(row["unlendable"], kind, "{row}");
        assert!(row.get("base_url").is_none(), "{row}");
    }
    assert_eq!(listed(&fleet, KEYED)["base_url"], KEYED_URL);
    assert_eq!(listed(&fleet, KEYED)["keyed"], true);
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body[KIND_FIELD], REFERENCE_KIND);
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert_eq!(lending.endpoints.len(), 2);
    assert_eq!(lending.keys.len(), 1);
    assert!(
        matches!(&keyed, LeaseOutcome::Granted { grant: LeaseGrant::ApiKey { key, host: None }, .. } if key.expose() == KEY),
        "the keyed endpoint's key was not lent"
    );
    assert_eq!(
        keyless,
        LeaseOutcome::Refused {
            code: LEASE_NOT_ASSIGNED.to_owned()
        }
    );
    assert_eq!(unnamed, refused_with(REFUSED_STALE_DEFINITION));
    eventually(NEVER_REFUSED, || {
        let page: Value = serde_json::from_str(&read(&linked.rig, &linked.id).body).unwrap();
        page[REFUSED_FIELD]
            == json!([
                { "class": "decisions", "name": KEYED, "code": REFUSED_NAME_TAKEN },
                { "class": "embeddings", "name": KEYLESS, "code": REFUSED_NAME_TAKEN },
            ])
    });
    let fleet: Value =
        serde_json::from_str(&linked.rig.send(Method::GET, FLEET_PATH, None).body).unwrap();
    assert_eq!(listed(&fleet, KEYED)["nodes"], json!([linked.id]));
    let after = read(&linked.rig, &linked.id);
    let withdrawn = put(&linked.rig, &linked.id, &etag(&after), json!([]));
    assert_eq!(withdrawn.status, StatusCode::OK, "{}", withdrawn.body);
    let audited = logs.text();
    assert_eq!(audited.matches(LENT_LINE).count(), 2, "{audited}");
    assert_eq!(audited.matches(WITHDREW_LINE).count(), 2, "{audited}");
    let told = ControlMessage::HubLending {
        tenure: lending.tenure.clone(),
        provider_accounts: lending.provider_accounts,
        providers: lending.providers,
        endpoints: lending.endpoints,
        mcp: lending.mcp,
        variables: lending.variables,
    }
    .encode()
    .unwrap();
    let said = [
        serde_json::to_string(&fleet).unwrap(),
        read(&linked.rig, &linked.id).body,
        given.body,
        String::from_utf8_lossy(&told).into_owned(),
        logs.text(),
    ];
    for text in said {
        for secret in [KEY, MOVED_KEY, CANARY, QUERY_CANARY, ENV_CANARY, CANARY_ENV] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }

    let again = read(&linked.rig, &linked.id);
    put(
        &linked.rig,
        &linked.id,
        &etag(&again),
        json!([{ "class": "decisions", "name": KEYED }]),
    );
    move_keyed(&linked.rig);
    let Ok(moved) = lent_to(&links, &linked.id) else {
        panic!("the hub could not say what it lends");
    };
    let renewed = |definition: &str| {
        lend(
            &links,
            &linked.id,
            ModelClass::Decisions.as_str(),
            KEYED,
            None,
            Some(definition),
        )
    };
    assert_eq!(renewed(&definition), refused_with(REFUSED_STALE_DEFINITION));
    assert!(
        matches!(renewed(&definition_of(&moved, KEYED)), LeaseOutcome::Granted { grant: LeaseGrant::ApiKey { key, .. }, .. } if key.expose() == MOVED_KEY),
        "the moved endpoint's new key was not lent for its new definition"
    );
    super::hub_provider_accounts::tell_management(
        &linked.rig,
        &linked.node,
        &linked.open,
        Management::Operational,
    );
    eventually(NEVER_MANAGED, || {
        lent_to(&links, &linked.id).is_ok_and(|lending| lending.endpoints.is_empty())
    });
    assert_eq!(
        lend(
            &links,
            &linked.id,
            ModelClass::Decisions.as_str(),
            KEYED,
            None,
            Some(&definition_of(&moved, KEYED)),
        ),
        LeaseOutcome::Refused {
            code: LEASE_NOT_MANAGING.to_owned()
        }
    );
    println!("{OWN_CONFIG_DONE}");
}

/// An endpoint whose key comes from a variable of the hub is lent with what
/// the variable holds on the hub when the node asks, and one whose variable
/// is not set stays on the hub with `key_unset`, which assigning it answers
/// too. The key reaches no answer, log line, or link message.
#[test]
fn an_endpoint_key_from_a_hub_variable_is_lent_as_the_hub_reads_it() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(ENV_KEY_TEST, &[(KEY_ENV, ENV_CANARY)]);
        return;
    }
    let logs = capture_logs();
    let linked = Linked::start_with(TestNode::local(Arc::default()).with_store());
    super::hub_provider_accounts::manage(&linked.rig, &linked.node, &linked.open);
    let mut file = ProvidersFile::load().unwrap();
    for (name, variable) in [(ENV_KEYED, KEY_ENV), (UNSET_KEYED, UNSET_KEY_ENV)] {
        let def = DecisionEndpointDef {
            protocol: DecisionProtocol::OpenAI,
            base_url: KEYED_URL.to_owned(),
            model: Some(MODEL.to_owned()),
            api_key_env: Some(variable.to_owned()),
            api_key: None,
            allow_http: None,
            images: None,
            usage_provider: None,
        };
        file.upsert_endpoint(name, &def).unwrap();
    }
    file.save().unwrap();
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());

    let fleet = linked.rig.send(Method::GET, FLEET_PATH, None);
    let before = read(&linked.rig, &linked.id);
    let unset = put(
        &linked.rig,
        &linked.id,
        &etag(&before),
        json!([{ "class": "decisions", "name": UNSET_KEYED }]),
    );
    let given = put(
        &linked.rig,
        &linked.id,
        &etag(&before),
        json!([{ "class": "decisions", "name": ENV_KEYED }]),
    );
    let Ok(lending) = lent_to(&links, &linked.id) else {
        panic!("the hub could not say what it lends");
    };
    let leased = lend(
        &links,
        &linked.id,
        ModelClass::Decisions.as_str(),
        ENV_KEYED,
        None,
        Some(&definition_of(&lending, ENV_KEYED)),
    );

    let page: Value = serde_json::from_str(&fleet.body).unwrap();
    let lent_row = listed(&page, ENV_KEYED);
    assert_eq!(lent_row["lendable"], true, "{lent_row}");
    assert_eq!(lent_row["keyed"], true, "{lent_row}");
    let unset_row = listed(&page, UNSET_KEYED);
    assert_eq!(unset_row["unlendable"], KEY_UNSET_KIND, "{unset_row}");
    assert_eq!(unset.status, StatusCode::UNPROCESSABLE_ENTITY);
    let refusal: Value = serde_json::from_str(&unset.body).unwrap();
    assert_eq!(refusal[KIND_FIELD], KEY_UNSET_KIND);
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    assert!(
        matches!(&leased, LeaseOutcome::Granted { grant: LeaseGrant::ApiKey { key, host: None }, .. } if key.expose() == ENV_CANARY),
        "the variable's key was not lent"
    );
    let told = ControlMessage::HubLending {
        tenure: lending.tenure.clone(),
        provider_accounts: lending.provider_accounts,
        providers: lending.providers,
        endpoints: lending.endpoints,
        mcp: lending.mcp,
        variables: lending.variables,
    }
    .encode()
    .unwrap();
    for text in [
        fleet.body,
        unset.body,
        given.body,
        String::from_utf8_lossy(&told).into_owned(),
        logs.text(),
    ] {
        assert!(!text.contains(ENV_CANARY), "{ENV_CANARY} in {text}");
    }
    println!("{OWN_CONFIG_DONE}");
}

/// A `providers.toml` that does not parse makes the hub's lists fail and
/// the node refuse what the hub lends, and neither the answers nor the log
/// repeat the line it failed on, whose URL carries a key.
#[test]
fn a_malformed_providers_file_is_logged_by_path_and_kind_alone() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(MALFORMED_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    let rig = Rig::start();
    let config = config_dir_path().unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(config.join(PROVIDERS_FILE), MALFORMED).unwrap();

    let unread = ProvidersFile::load().unwrap_err();
    let fleet = rig.send(Method::GET, FLEET_PATH, None);
    let screened = own_endpoint_names();

    assert!(unread.to_string().contains(MALFORMED_CANARY));
    assert_eq!(unread.kind(), INVALID_KIND);
    assert_eq!(fleet.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(screened.is_none());
    let logged = logs.text();
    assert!(logged.contains(INVALID_KIND), "{logged}");
    for text in [fleet.body, logged] {
        assert!(!text.contains(MALFORMED_CANARY), "{text}");
    }
    println!("{OWN_CONFIG_DONE}");
}

enum Editing {
    ProviderAccounts,
    Endpoints,
}

/// A rename renames a definition first and what the hub lends of it after,
/// holding its edit lock throughout. A list read meanwhile waits for it,
/// and answers nothing once it waited too long, never a list that names
/// the renamed one under neither name.
#[test_case(Editing::ProviderAccounts ; "provider_accounts")]
#[test_case(Editing::Endpoints ; "endpoints")]
fn a_list_read_during_an_edit_waits_for_it(editing: Editing) {
    let linked = Linked::start_with(TestNode::local(Arc::default()).with_store());
    super::hub_provider_accounts::manage(&linked.rig, &linked.node, &linked.open);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let edit = match editing {
        Editing::ProviderAccounts => lock_provider_account_edits(&links.store).unwrap(),
        Editing::Endpoints => lock_endpoints(&links.store).unwrap(),
    };

    let during = lent_to(&links, &linked.id);
    drop(edit);
    let after = lent_to(&links, &linked.id);

    assert!(
        matches!(&during, Err(Failure::Unreadable(reason)) if reason == EDIT_UNDER_WAY),
        "a list was read during an edit"
    );
    assert!(after.is_ok(), "the hub could not say what it lends");
}

fn lending_of(name: &str, origin: &str, key: &str) -> Lending {
    Lending {
        keys: [(
            (ModelClass::Decisions.as_str().to_owned(), name.to_owned()),
            key_digest(key, None),
        )]
        .into(),
        endpoints: vec![HubEndpoint {
            version: HUB_ENDPOINT_VERSION,
            class: ModelClass::Decisions,
            name: name.to_owned(),
            protocol: DecisionProtocol::OpenAI.as_str().to_owned(),
            base_url: KEYED_URL.to_owned(),
            model: MODEL.to_owned(),
            dimensions: None,
            images: None,
            allow_http: false,
            keyed: true,
            origin: Some(origin.to_owned()),
        }],
        ..Lending::default()
    }
}

/// A key the hub replaced revokes the node's lease of it, so the node
/// drops its copy and asks again for the definition it holds. An endpoint
/// the hub renamed with its key kept stays leased, as the node takes the
/// lease over to the new name.
#[test_case(KEYED, ENDPOINT_ORIGIN, KEY, false ; "unchanged")]
#[test_case(KEYED, ENDPOINT_ORIGIN, MOVED_KEY, true ; "key_replaced")]
#[test_case(RENAMED_KEYED, ENDPOINT_ORIGIN, KEY, false ; "renamed")]
#[test_case(RENAMED_KEYED, ENDPOINT_ORIGIN, MOVED_KEY, true ; "renamed_with_another_key")]
#[test_case(RENAMED_KEYED, OTHER_ENDPOINT_ORIGIN, KEY, true ; "another_origin")]
fn an_endpoint_lease_ends_unless_its_key_stays_under_its_name_or_a_rename(
    name: &str,
    origin: &str,
    key: &str,
    revoked: bool,
) {
    let changes = lending_changes(
        &lending_of(KEYED, ENDPOINT_ORIGIN, KEY),
        &lending_of(name, origin, key),
    );

    let revocations: Vec<&ControlMessage> = changes
        .iter()
        .filter(|message| matches!(message, ControlMessage::LeaseRevoked { .. }))
        .collect();
    let expected = ControlMessage::LeaseRevoked {
        resource: LeaseResource::ProviderAccount,
        provider: ModelClass::Decisions.as_str().to_owned(),
        name: KEYED.to_owned(),
    };
    assert_eq!(
        revocations,
        revoked.then_some(&expected).into_iter().collect::<Vec<_>>()
    );
    assert_eq!(changes.is_empty(), !revoked && name == KEYED);
}

/// A node given an endpoint without its key keeps it so when the hub
/// saves a key for it later and the form is saved again for another
/// endpoint: the list says so, and no key is lent until the key is chosen.
#[test]
fn a_keyless_assignment_stays_keyless_when_the_hub_adds_a_key() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(KEYLESS_TEST, &[]);
        return;
    }
    let linked = Linked::start_with(TestNode::local(Arc::default()).with_store());
    super::hub_provider_accounts::manage(&linked.rig, &linked.node, &linked.open);
    write_keyless(&[KEYLESS_DECISION, SPARE_DECISION]);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let first = read(&linked.rig, &linked.id);
    let given = put(
        &linked.rig,
        &linked.id,
        &etag(&first),
        json!([{ "class": "decisions", "name": KEYLESS_DECISION, "keyless": true }]),
    );
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);

    save_decision_credentials(&linked.rig.hub.state_dir, KEYLESS_DECISION, KEY).unwrap();
    let keyed: Value = serde_json::from_str(&read(&linked.rig, &linked.id).body).unwrap();
    let row = listed(&keyed, KEYLESS_DECISION).clone();
    let resaved = put(
        &linked.rig,
        &linked.id,
        &format!("\"{}\"", keyed[REVISION_FIELD].as_str().unwrap()),
        json!([
            { "class": "decisions", "name": KEYLESS_DECISION, "keyless": row["assigned_keyless"] },
            { "class": "decisions", "name": SPARE_DECISION, "keyless": true },
        ]),
    );
    let Ok(lending) = lent_to(&links, &linked.id) else {
        panic!("the hub could not say what it lends");
    };

    assert_eq!(row["keyed"], true, "{row}");
    assert_eq!(row["assigned"], true, "{row}");
    assert_eq!(row["assigned_keyless"], true, "{row}");
    assert_eq!(resaved.status, StatusCode::OK, "{}", resaved.body);
    let after: Value = serde_json::from_str(&resaved.body).unwrap();
    assert_eq!(listed(&after, KEYLESS_DECISION)["assigned_keyless"], true);
    assert!(lending.keys.is_empty(), "{lending:?}");
    assert!(
        lending
            .endpoints
            .iter()
            .all(|endpoint| endpoint.name != KEYLESS_DECISION)
    );
    assert_eq!(
        lend(
            &links,
            &linked.id,
            ModelClass::Decisions.as_str(),
            KEYLESS_DECISION,
            None,
            None,
        ),
        refused_with(LEASE_NOT_ASSIGNED)
    );
    println!("{OWN_CONFIG_DONE}");
}

/// Writes keyless decision endpoints of the hub's own under `names`.
fn write_keyless(names: &[&str]) {
    let mut file = ProvidersFile::load().unwrap();
    for name in names {
        let def = DecisionEndpointDef {
            protocol: DecisionProtocol::OpenAI,
            base_url: KEYED_URL.to_owned(),
            model: Some(MODEL.to_owned()),
            api_key_env: None,
            api_key: None,
            allow_http: None,
            images: None,
            usage_provider: None,
        };
        file.upsert_endpoint(name, &def).unwrap();
    }
    file.save().unwrap();
}
