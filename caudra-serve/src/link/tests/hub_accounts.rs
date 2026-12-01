//! Which hub accounts a node may use: the hub's own list, read and
//! replaced against its revision, with no secret in any answer.

use std::sync::Arc;

use caudra_storage::accounts::{
    AccountId, AccountIdentity, AccountName, StoredAccount, StoredSecret, save_account,
};
use caudra_storage::auth::{OAuthTokens, ProviderCredentials};
use http::header::{ETAG, IF_MATCH};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{KIND_FIELD, Linked, Rig, TestNode};
use crate::instance::SERVE_DIRECTORY;
use crate::link::hub_accounts::HubAccountsStore;
use crate::test_server::Reply;

const SUBSCRIPTION_PROVIDER: &str = "anthropic";
const KEY_PROVIDER: &str = "openrouter";
const WORK: &str = "work";
const SPARE: &str = "spare";
const ACCESS: &str = "sk-ant-oat-canary-access";
const REFRESH: &str = "sk-ant-ort-canary-refresh";
const KEY: &str = "sk-or-canary-key";
const CREATED_AT: u64 = 1_767_225_600_000;
const STALE_REVISION: &str = "\"41\"";
const ACCOUNTS_FIELD: &str = "accounts";
const WARNING_FIELD: &str = "warning";
const REVISION_FIELD: &str = "revision";

fn path(id: &str) -> String {
    format!("/api/nodes/{id}/hub-accounts")
}

fn store(rig: &Rig, provider: &str, name: &str, secret: StoredSecret) {
    save_account(
        &rig.hub.state_dir,
        &AccountId::new(provider, AccountName::new(name).unwrap()),
        &StoredAccount {
            secret,
            identity: AccountIdentity::default(),
            created_at: CREATED_AT,
        },
    )
    .unwrap();
}

fn vault(rig: &Rig) {
    store(
        rig,
        SUBSCRIPTION_PROVIDER,
        WORK,
        StoredSecret::OAuth(OAuthTokens {
            access: ACCESS.into(),
            refresh: REFRESH.into(),
            expires: u64::MAX,
            account_id: None,
        }),
    );
    store(
        rig,
        KEY_PROVIDER,
        SPARE,
        StoredSecret::ApiKey(ProviderCredentials {
            api_key: KEY.into(),
            host: None,
        }),
    );
}

fn read(rig: &Rig, id: &str) -> Reply {
    rig.hub.send(Method::GET, &path(id), |request| {
        request.bearer_auth(&rig.token)
    })
}

fn put(rig: &Rig, id: &str, revision: Option<&str>, assigned: Value) -> Reply {
    rig.hub.send(Method::PUT, &path(id), |request| {
        let request = request
            .bearer_auth(&rig.token)
            .json(&json!({ "assigned": assigned }));
        match revision {
            Some(revision) => request.header(IF_MATCH, revision),
            None => request,
        }
    })
}

fn etag(reply: &Reply) -> String {
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    format!("\"{}\"", body[REVISION_FIELD].as_str().unwrap())
}

fn assigned(reply: &Reply) -> Vec<(String, String)> {
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    body[ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .filter(|account| account["assigned"] == true)
        .map(|account| {
            (
                account["provider"].as_str().unwrap().to_owned(),
                account["account"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn work() -> Value {
    json!([{ "provider": SUBSCRIPTION_PROVIDER, "account": WORK }])
}

#[test]
fn a_node_is_given_hub_accounts_by_name_and_never_their_secrets() {
    let linked = Linked::start(Arc::default());
    vault(&linked.rig);

    let listed = read(&linked.rig, &linked.id);
    assert_eq!(listed.status, StatusCode::OK, "{}", listed.body);
    assert!(listed.headers.contains_key(ETAG));
    assert!(assigned(&listed).is_empty());

    let changed = put(&linked.rig, &linked.id, Some(&etag(&listed)), work());

    assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    assert_eq!(
        assigned(&changed),
        [(SUBSCRIPTION_PROVIDER.to_owned(), WORK.to_owned())]
    );
    for reply in [&listed, &changed] {
        for secret in [ACCESS, REFRESH, KEY] {
            assert!(!reply.body.contains(secret), "{secret} in {}", reply.body);
        }
    }
}

#[test_case(None, StatusCode::PRECONDITION_REQUIRED, "revision_required" ; "without_a_revision")]
#[test_case(Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, "stale_revision" ; "at_a_stale_revision")]
fn a_change_names_the_revision_it_read(revision: Option<&str>, status: StatusCode, kind: &str) {
    let linked = Linked::start(Arc::default());
    vault(&linked.rig);

    let refused = put(&linked.rig, &linked.id, revision, work());

    assert_eq!(refused.status, status, "{}", refused.body);
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body[KIND_FIELD], kind);
}

#[test]
fn only_an_account_the_hub_stores_can_be_given() {
    let linked = Linked::start(Arc::default());
    let listed = read(&linked.rig, &linked.id);

    let refused = put(&linked.rig, &linked.id, Some(&etag(&listed)), work());

    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
}

#[test]
fn an_unknown_node_has_no_hub_accounts() {
    let rig = Rig::start();

    assert_eq!(read(&rig, "no-such-node").status, StatusCode::NOT_FOUND);
}

#[test]
fn sharing_a_consumer_subscription_with_a_second_node_warns() {
    let linked = Linked::start(Arc::default());
    vault(&linked.rig);
    let second = TestNode::local(Arc::default());
    let _open = second.pair(&linked.rig.invite()).unwrap();
    let first = read(&linked.rig, &linked.id);
    let given = put(&linked.rig, &linked.id, Some(&etag(&first)), work());
    let body: Value = serde_json::from_str(&given.body).unwrap();
    assert!(body.get(WARNING_FIELD).is_none(), "{body}");

    let shared = put(&linked.rig, &second.id(), Some(&etag(&given)), work());

    let body: Value = serde_json::from_str(&shared.body).unwrap();
    assert!(body[WARNING_FIELD].as_str().is_some(), "{body}");
}

#[test]
fn a_revoked_node_loses_its_hub_accounts() {
    let linked = Linked::start(Arc::default());
    vault(&linked.rig);
    let listed = read(&linked.rig, &linked.id);
    put(&linked.rig, &linked.id, Some(&etag(&listed)), work());

    assert_eq!(linked.rig.revoke(&linked.id), StatusCode::NO_CONTENT);

    let root = linked
        .rig
        .hub
        .state_dir
        .persistent_path()
        .canonicalize()
        .unwrap();
    let (_, kept) = HubAccountsStore::open(&root.join(SERVE_DIRECTORY))
        .unwrap()
        .assigned(&linked.id)
        .unwrap();
    assert!(kept.is_empty());
}
