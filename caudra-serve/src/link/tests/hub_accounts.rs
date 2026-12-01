//! Which hub accounts a node may use: the hub's own list, read and
//! replaced against its revision, with no secret in any answer, and what
//! the hub lends a node over its link.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_providers::accounts::hub::{HubCredentials, Lease};

use caudra_storage::accounts::{
    AccountId, AccountIdentity, AccountName, StoredAccount, StoredAccountHealth, StoredQuotaWindow,
    StoredSecret, save_account,
};
use caudra_storage::auth::{OAuthTokens, ProviderCredentials};
use http::header::{ETAG, IF_MATCH};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use test_case::test_case;

use super::{KIND_FIELD, Linked, Rig, TestNode, eventually};
use crate::instance::SERVE_DIRECTORY;
use crate::link::hub_accounts::{HubAccountsStore, LEASE_NOT_ASSIGNED};
use crate::link::hub_leases::HubLeases;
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
const NODE_FILE: &str = "link/hub-accounts.json";
const NEVER_LEASED: &str = "the node never held the hub's lease";
const NEVER_WITHDRAWN: &str = "the hub never withdrew the node's lease";
const NEVER_READ: &str = "the hub never showed the node's quota reading";
const FLEET_PATH: &str = "/api/hub-accounts";
const READINGS_FIELD: &str = "readings";
const WINDOW_KIND: &str = "five_hour";
const USED_PERCENT: f32 = 42.0;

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

/// The hub's id, as the node pinned it.
fn hub_id(linked: &Linked) -> String {
    linked.node.trust.list().unwrap().pop().unwrap().id
}

fn leases(linked: &Linked) -> Arc<HubLeases> {
    Arc::clone(linked.node.store.as_ref().unwrap().hub_leases())
}

fn work_name() -> AccountName {
    AccountName::new(WORK).unwrap()
}

/// Gives the node `work` and waits until it holds the hub's lease.
fn leased() -> Linked {
    let linked = Linked::start_with(TestNode::local(Arc::default()).with_store());
    vault(&linked.rig);
    let listed = read(&linked.rig, &linked.id);
    put(&linked.rig, &linked.id, Some(&etag(&listed)), work());
    let (leases, hub) = (leases(&linked), hub_id(&linked));
    eventually(NEVER_LEASED, || {
        leases.held(&hub, SUBSCRIPTION_PROVIDER, &work_name())
            == Some(Lease::Access(OAuthTokens {
                access: ACCESS.into(),
                refresh: String::new(),
                expires: u64::MAX,
                account_id: None,
            }))
    });
    linked
}

/// Every file under `root`, read whole.
fn files_under(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(bytes) = fs::read(&path) {
                files.push((path, bytes));
            }
        }
    }
    files
}

/// The node keeps the names of the accounts it may use on disk, and what
/// the hub lent it in memory only: no token reaches any file of its state.
#[test]
fn a_node_leases_its_hub_accounts_and_keeps_no_secret_on_disk() {
    let linked = leased();

    let kept = fs::read_to_string(linked.node.root().join(NODE_FILE)).unwrap();
    assert!(kept.contains(WORK), "{kept}");
    for (path, bytes) in files_under(linked.node.root()) {
        let text = String::from_utf8_lossy(&bytes);
        for secret in [ACCESS, REFRESH, KEY] {
            assert!(!text.contains(secret), "{secret} in {}", path.display());
        }
    }
}

#[test]
fn taking_an_account_off_a_node_withdraws_its_lease() {
    let linked = leased();
    let listed = read(&linked.rig, &linked.id);

    put(&linked.rig, &linked.id, Some(&etag(&listed)), json!([]));

    let (leases, hub) = (leases(&linked), hub_id(&linked));
    eventually(NEVER_WITHDRAWN, || {
        leases
            .held(&hub, SUBSCRIPTION_PROVIDER, &work_name())
            .is_none()
            && leases.assigned().is_empty()
    });
}

#[test]
fn revoking_a_node_withdraws_its_leases() {
    let linked = leased();

    assert_eq!(linked.rig.revoke(&linked.id), StatusCode::NO_CONTENT);

    let (leases, hub) = (leases(&linked), hub_id(&linked));
    eventually(NEVER_WITHDRAWN, || {
        leases
            .held(&hub, SUBSCRIPTION_PROVIDER, &work_name())
            .is_none()
    });
}

/// A node's quota reading of a hub account reaches the hub, which shows it
/// as that node's, beside the account, never added to another's.
#[test]
fn a_nodes_quota_reading_shows_on_the_hub_as_its_own() {
    let linked = leased();
    let reading = StoredAccountHealth {
        provider: SUBSCRIPTION_PROVIDER.to_owned(),
        account: WORK.to_owned(),
        windows: vec![StoredQuotaWindow {
            kind: WINDOW_KIND.to_owned(),
            scope: None,
            used_percent: USED_PERCENT,
            resets_at: None,
            length_secs: None,
            source: None,
        }],
        blocked_until: None,
        blocked_reason: None,
        observed_at: CREATED_AT,
    };

    leases(&linked).report_quota(
        &hub_id(&linked),
        SUBSCRIPTION_PROVIDER,
        &work_name(),
        &reading,
    );

    let fleet = || {
        let reply = linked.rig.hub.send(Method::GET, FLEET_PATH, |request| {
            request.bearer_auth(&linked.rig.token)
        });
        serde_json::from_str::<Value>(&reply.body).unwrap()
    };
    eventually(NEVER_READ, || {
        fleet()[ACCOUNTS_FIELD]
            .as_array()
            .unwrap()
            .iter()
            .any(|account| {
                account[READINGS_FIELD]
                    .as_array()
                    .is_some_and(|readings| !readings.is_empty())
            })
    });
    let body = fleet();
    let work = body[ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|account| account["account"] == WORK)
        .unwrap();
    assert_eq!(work["nodes"], json!([linked.id]));
    assert_eq!(work[READINGS_FIELD][0]["node"], linked.id.as_str());
    assert_eq!(
        work[READINGS_FIELD][0]["windows"][0]["used_percent"],
        json!(USED_PERCENT)
    );
    let node: Value = serde_json::from_str(&read(&linked.rig, &linked.id).body).unwrap();
    let listed = node[ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|account| account["account"] == WORK)
        .unwrap();
    assert_eq!(listed["usage"]["node"], linked.id.as_str());
}

/// A node that asks for an account the hub gave only another node, as a
/// node that lies about its list would, is refused.
#[test]
fn a_lease_of_another_nodes_account_is_refused() {
    let linked = leased();
    let other = TestNode::local(Arc::default());
    let _open = other.pair(&linked.rig.invite()).unwrap();
    let listed = read(&linked.rig, &other.id());
    let spare = json!([{ "provider": KEY_PROVIDER, "account": SPARE }]);
    put(&linked.rig, &other.id(), Some(&etag(&listed)), spare);

    let refused = leases(&linked)
        .lease(
            &hub_id(&linked),
            KEY_PROVIDER,
            &AccountName::new(SPARE).unwrap(),
            None,
        )
        .unwrap_err();

    assert!(
        refused.to_string().contains(LEASE_NOT_ASSIGNED),
        "{refused}"
    );
}

/// A node that starts while its hub is offline still lists the accounts it
/// was given, with nothing lent, so its own accounts serve instead.
#[test]
fn a_node_restarted_with_its_hub_offline_lists_its_hub_accounts_unleased() {
    let linked = leased();
    let (root, hub) = (linked.node.root().to_path_buf(), hub_id(&linked));

    let restarted = HubLeases::open(&root.canonicalize().unwrap()).unwrap();

    let assigned = restarted.assigned();
    assert_eq!(assigned.len(), 1);
    assert_eq!(assigned[0].account, work_name());
    assert!(
        restarted
            .held(&hub, SUBSCRIPTION_PROVIDER, &work_name())
            .is_none()
    );
    assert!(
        restarted
            .lease(&hub, SUBSCRIPTION_PROVIDER, &work_name(), None)
            .is_err()
    );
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
