//! Which hub provider accounts a node may use: the hub's own list, read and
//! replaced against its revision, with no secret in any answer, and what
//! the hub lends a node over its link.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use caudra_config::providers::{PROVIDERS_FILE, ProviderAccountDef, ProviderDef, ProvidersFile};
use caudra_link::control::{
    HubProvider, HubProviderAccount, HubProviderAccountKind as WireKind, LeaseGrant, LeaseOutcome,
    LeaseResource, Message as ControlMessage, REFUSED_BASE_URL, REFUSED_TAKEN,
};
use caudra_link::{HubTrust, Management};
use caudra_providers::provider::ProviderKind;
use caudra_providers::provider_accounts::hub::{HubLeases as _, Lease};
use caudra_providers::provider_accounts::{
    CredentialSource, PoolChange, PoolChangeError, PoolChanged, ProviderAccountSecret,
    ResolvedProviderAccount, WindowKind,
};
use caudra_providers::{AgentError, ProviderUsage, UsageLimit};
use caudra_storage::StateDir;
use caudra_storage::auth::{KeyOrigin, OAuthTokens, ProviderCredentials};
use caudra_storage::paths::config_dir_path;
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountId, ProviderAccountName, StoredProviderAccount,
    StoredProviderAccountHealth, StoredQuotaWindow, StoredSecret, load_provider_account,
    load_provider_account_health, save_provider_account,
};
use futures_lite::future;
use http::header::{ETAG, IF_MATCH};
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::Semaphore;

use super::{KIND_FIELD, Linked, OpenLink, Probe, Rig, TestNode, eventually, now_ms};
use crate::Access;
use crate::instance::SERVE_DIRECTORY;
use crate::link::NodeDeadlines;
use crate::link::hub_leases::HubLeases;
use crate::link::hub_provider_accounts::{
    Assignment, HubProviderAccountsStore, LEASE_NOT_ASSIGNED, LEASE_NOT_MANAGING, Lending,
    NODES_AT_ONCE, NodeReading, ask_each, fits, lend, lent_to, lessees, managed_in,
};
use crate::link::hub_providers::tests::{NINFER, NINFER_WINDOW, ninfer, told};
use crate::link::hub_providers::{Exports, HUB_PROVIDERS_PATH, REFERENCE_KIND};
use crate::link::lending_changes;
use crate::link::vault_quota::SIGN_IN_REFUSED;
use crate::manage::Managers;
use crate::manage::provider_accounts::{
    Editable, PROVIDER_ACCOUNTS_REFRESH_PATH, PoolSource, ProviderPool,
};
use crate::manage::providers::{PROVIDER_PATH, PROVIDERS_PATH};
use crate::test_logs::{LogCapture, capture_logs};
use crate::test_server::{
    OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, TestServer, in_own_config, self_path,
};

pub(super) const SUBSCRIPTION_PROVIDER: &str = "anthropic";
pub(super) const KEY_PROVIDER: &str = "openrouter";
pub(super) const WORK: &str = "work";
pub(super) const SPARE: &str = "spare";
pub(super) const ACCESS: &str = "sk-ant-oat-canary-access";
pub(super) const REFRESH: &str = "sk-ant-ort-canary-refresh";
pub(super) const KEY: &str = "sk-or-canary-key";
const MOVED_KEY: &str = "sk-or-canary-moved-key";
const ORIGIN: &str = "4b1d";
const OTHER_ORIGIN: &str = "5c2e";
const RENAMED_NINFER: &str = "ninfer-rig";
const CREATED_AT: u64 = 1_767_225_600_000;
const STALE_REVISION: &str = "\"41\"";
const PROVIDER_ACCOUNTS_FIELD: &str = "provider_accounts";
const WARNING_FIELD: &str = "warning";
const REVISION_FIELD: &str = "revision";
const NODE_FILE: &str = "link/hub-provider-accounts.json";
const RETIRED_NODE_FILE: &str = "link/hub-credentials.json";
const OLDEST_NODE_FILE: &str = "link/hub-accounts.json";
pub(super) const HUB_FILE: &str = "hub-provider-accounts.json";
const RETIRED_HUB_FILE: &str = "hub-credentials.json";
const RETIRED_CONTENT: &str = "{\"version\":1,\"nodes\":{\"retired\":{}}}";
const CURRENT_CONTENT: &str = "{\"version\":1,\"nodes\":{\"current\":{}}}";
const NEVER_LEASED: &str = "the node never held the hub's lease";
const NEVER_WITHDRAWN: &str = "the hub never withdrew the node's lease";
const NEVER_READ: &str = "the hub never showed the node's quota reading";
const FLEET_PATH: &str = "/api/hub-provider-accounts";
const FLEET_REFRESH_PATH: &str = "/api/hub-provider-accounts/refresh";
const HUB_READING_FIELD: &str = "hub_reading";
const STATE_FIELD: &str = "state";
const NOT_READ: &str = "not_read";
const READ_STATE: &str = "read";
const UNSUPPORTED_STATE: &str = "unsupported";
const NEVER_READ_ITSELF: &str = "the hub never read its own provider account's quota";
const NEVER_ASKED_NODE: &str = "the hub never asked the node to read its quota";
/// More nodes than a refresh asks at once.
const MANY_NODES: usize = 6;
const LEASED_NODE: &str = "leased";
const IDLE_NODE: &str = "idle";
/// What a refresh waits for a node's report in the tests that never let it
/// pass.
const REPORT_WITHIN: Duration = Duration::from_secs(20);
const MANAGED_A_NODE: &str = "a request managed a node";
const REFRESH_OPERATION: &str = "provider_accounts.refresh";
const ACCEPTED_STATUS: &str = "status=202";
const TIMEOUT_STATUS: &str = "status=504";
/// What a provider that refuses a read says, which the hub must never pass on.
const PROVIDER_ANSWER: &str = "ada@example.com may not read sk-ant-oat-canary-access";
const UNAUTHORIZED: u16 = 401;
const SERVER_ERROR: u16 = 500;
const REFRESHING_FIELD: &str = "refreshing";
const DECOY_ACCESS: &str = "sk-ant-oat-canary-routed";
const READINGS_FIELD: &str = "readings";
const WINDOW_KIND: &str = "five_hour";
const USED_PERCENT: f32 = 42.0;
const CREDITS_LABEL: &str = "Credits";
const CREDITS_DETAIL: &str = "21,103 left, in use";
const COPILOT: &str = "copilot";
const COPILOT_ENTERPRISE: &str = "copilot-enterprise";
const ENTERPRISE_HOST: &str = "myco.ghe.com";
const COPILOT_SCOPE: &str = "read:user";
const COPILOT_WARNING_NAMES: &str = "Copilot";
const ROTATED_KEY: &str = "sk-or-canary-rotated";
const MANAGED_FIELD: &str = "managed";
const LEASABLE_FIELD: &str = "leasable";
const LIMIT_FIELD: &str = "limit_bytes";
const NOT_MANAGING_KIND: &str = "not_managing";
const NOT_LEASABLE_KIND: &str = "not_leasable";
const TOO_MANY_KIND: &str = "too_many_provider_accounts";
const NEVER_SET: &str = "the node's pins stayed busy";
const NEVER_MANAGED: &str = "the hub never heard that it manages the node";
const NEVER_ROTATED: &str = "the node never held the hub's new key";
const NEVER_TOLD: &str = "the node never heard its whole list";
pub(super) const DEFINED: &str = "ninfer";
const DEFINED_PROTOCOL: &str = "openai";
pub(super) const DEFINED_URL: &str = "https://ninfer.example.com/v1";
const UNSAFE_URL: &str = "https://ninfer.example.com/v1?key=sk";
const KEYLESS_KIND: &str = "keyless";
pub(super) const KEYLESS_PROVIDER_ACCOUNT: &str = "default";
const BASE_URL_FIELD: &str = "base_url";
const REFUSED_FIELD: &str = "refused";
const NEVER_REFUSED: &str = "the hub never showed the node's refusal";
const REFUSAL_TEST: &str =
    "link::tests::hub_provider_accounts::a_hub_shows_which_custom_provider_a_node_refused";
const EXPORT_TEST: &str = "link::tests::hub_provider_accounts::a_custom_provider_whose_definition_holds_a_secret_never_leaves_the_hub";
const LEND_ONLY_TEST: &str =
    "link::tests::hub_provider_accounts::a_lend_only_provider_account_is_still_lent_to_its_node";
const LEND_ONLY_FIELD: &str = "lend_only";
const CANARY_ENV: &str = "CAUDRA_TEST_GATEWAY_CANARY";
const CANARY: &str = "sk-canary-gateway";
const USER_CANARY: &str = "sk-canary-user";
const QUERY_CANARY: &str = "sk-canary-query";
const REFERENCED_URL: &str = "https://gw.example.com/{env:CAUDRA_TEST_GATEWAY_CANARY}/v1";
/// Each provider's table past its protocol, as written into the hub's
/// `providers.toml` by hand.
const SECRET_DEFINITIONS: [(&str, &str); 5] = [
    (
        "refgw",
        "base_url = \"https://gw.example.com/{env:CAUDRA_TEST_GATEWAY_CANARY}/v1\"",
    ),
    (
        "usergw",
        "base_url = \"https://ada:sk-canary-user@gw.example.com/v1\"",
    ),
    (
        "querygw",
        "base_url = \"https://gw.example.com/v1?key=sk-canary-query\"",
    ),
    (
        "defaultgw",
        "base_url = \"https://ninfer.example.com/v1\"\ndefault_model = \"defaultgw/{env:CAUDRA_TEST_GATEWAY_CANARY}\"",
    ),
    (
        "purposegw",
        "base_url = \"https://ninfer.example.com/v1\"\npurposes = { fast = \"{env:CAUDRA_TEST_GATEWAY_CANARY}\" }",
    ),
];
const SECRET_REASONS: [(&str, &str); 5] = [
    ("refgw", REFERENCE_KIND),
    ("usergw", REFUSED_BASE_URL),
    ("querygw", REFUSED_BASE_URL),
    ("defaultgw", REFERENCE_KIND),
    ("purposegw", REFERENCE_KIND),
];
const UNLENDABLE_FIELD: &str = "unlendable";
const KEYLESS_TEST: &str =
    "link::tests::hub_provider_accounts::a_key_added_later_never_rides_on_a_keyless_assignment";
const API_KEY_KIND: &str = "api_key";
const SIMULTANEOUS_TEST: &str =
    "link::tests::hub_provider_accounts::simultaneous_additions_of_one_provider_save_it_once";
const FIRST_GATEWAY: &str = "first-gateway";
const SECOND_GATEWAY: &str = "second-gateway";
/// A provider account name as long as a name may be, so few fill a message.
const LONG_NAME_BYTES: usize = 60;
const FACTS_TEST: &str = "link::tests::hub_provider_accounts::a_hub_lends_its_providers_whole_definition_again_once_edited";
/// What the node logs each time it refuses a definition it is told.
const NODE_REFUSED_LINE: &str = "refused a provider the hub defined";
const NEVER_RETOLD: &str = "the node never heard the edited definition";
const CHANGED_OUTPUT: u32 = 16_384;
const PROVIDERS_FIELD: &str = "providers";
const DEFINITION_FIELD: &str = "definition";
const MODEL_DEFAULTS_FIELD: &str = "model_defaults";
const MAX_OUTPUT_FIELD: &str = "max_output_tokens";
const SLUG_PLACEHOLDER: &str = "{slug}";

fn path(id: &str) -> String {
    format!("/api/nodes/{id}/hub-provider-accounts")
}

pub(super) fn store(rig: &Rig, provider: &str, name: &str, secret: StoredSecret) {
    save_provider_account(
        &rig.hub.state_dir,
        &ProviderAccountId::new(provider, ProviderAccountName::new(name).unwrap()),
        &StoredProviderAccount {
            secret,
            identity: AccountIdentity::default(),
            created_at: CREATED_AT,
        },
    )
    .unwrap();
}

pub(super) fn vault(rig: &Rig) {
    store(
        rig,
        SUBSCRIPTION_PROVIDER,
        WORK,
        StoredSecret::OAuth(OAuthTokens {
            access: ACCESS.into(),
            refresh: REFRESH.into(),
            expires: u64::MAX,
            refresh_expires: None,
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
            origin: None,
        }),
    );
}

pub(super) fn key(key: &str) -> StoredSecret {
    StoredSecret::ApiKey(ProviderCredentials {
        api_key: key.into(),
        host: None,
        origin: None,
    })
}

/// Lets the hub manage the node, as `caudra link manage` does, and waits
/// until the hub heard it.
pub(super) fn manage(rig: &Rig, node: &TestNode, open: &OpenLink) {
    tell_management(rig, node, open, Management::Managing);
}

pub(super) fn tell_management(rig: &Rig, node: &TestNode, open: &OpenLink, management: Management) {
    tell_hub_management(rig, node, open, management);
    if let Some(store) = &node.store {
        store.management_changed();
    }
}

/// Saves `management` on the node and tells the hub, until the hub heard
/// it, without waking the node's own channels.
pub(super) fn tell_hub_management(
    rig: &Rig,
    node: &TestNode,
    open: &OpenLink,
    management: Management,
) {
    let pin = node.trust.list().unwrap().pop().unwrap();
    eventually(NEVER_SET, || {
        node.trust.set_management(&pin.id, management).is_ok()
    });
    let tenure = node
        .trust
        .managing_hub(now_ms())
        .unwrap()
        .map(|(_, enrollment)| enrollment.tenure().clone());
    open.link
        .control()
        .send(ControlMessage::Management { management, tenure })
        .unwrap();
    let managed = management == Management::Managing;
    eventually(NEVER_MANAGED, || {
        rig.node(&node.id())
            .is_some_and(|listed| listed[MANAGED_FIELD] == managed)
    });
}

/// A hub that manages a node it linked with.
pub(super) fn managed(node: TestNode) -> Linked {
    let linked = Linked::start_with(node);
    manage(&linked.rig, &linked.node, &linked.open);
    linked
}

/// The node's pins, which say which hub manages it, as its link store
/// reads them.
fn managers_of(linked: &Linked) -> Managers {
    Arc::new(HubTrust::open(&linked.node.root().canonicalize().unwrap()).unwrap())
}

pub(super) fn read(rig: &Rig, id: &str) -> Reply {
    rig.hub.send(Method::GET, &path(id), |request| {
        request.bearer_auth(&rig.token)
    })
}

pub(super) fn put(rig: &Rig, id: &str, revision: Option<&str>, assigned: Value) -> Reply {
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

pub(super) fn etag(reply: &Reply) -> String {
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    format!("\"{}\"", body[REVISION_FIELD].as_str().unwrap())
}

fn assigned(reply: &Reply) -> Vec<(String, String)> {
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    body[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .filter(|provider_account| provider_account["assigned"] == true)
        .map(|provider_account| {
            (
                provider_account["provider"].as_str().unwrap().to_owned(),
                provider_account["provider_account"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
            )
        })
        .collect()
}

pub(super) fn work() -> Value {
    json!([{ "provider": SUBSCRIPTION_PROVIDER, "provider_account": WORK }])
}

#[test]
fn a_node_is_given_hub_provider_accounts_by_name_and_never_their_secrets() {
    let linked = managed(TestNode::local(Arc::default()));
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
    let fleet_page = fleet(&linked.rig);
    let node_page: Value = serde_json::from_str(&changed.body).unwrap();
    for page in [&node_page, &fleet_page] {
        assert_eq!(
            provider_account_in(page, SUBSCRIPTION_PROVIDER)["provider_name"],
            ProviderKind::Anthropic.display_name()
        );
    }
    for reply in [&listed, &changed] {
        for secret in [ACCESS, REFRESH, KEY] {
            assert!(!reply.body.contains(secret), "{secret} in {}", reply.body);
        }
    }
}

#[test_case(None, StatusCode::PRECONDITION_REQUIRED, "revision_required" ; "without_a_revision")]
#[test_case(Some(STALE_REVISION), StatusCode::PRECONDITION_FAILED, "stale_revision" ; "at_a_stale_revision")]
fn a_change_names_the_revision_it_read(revision: Option<&str>, status: StatusCode, kind: &str) {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);

    let refused = put(&linked.rig, &linked.id, revision, work());

    assert_eq!(refused.status, status, "{}", refused.body);
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body[KIND_FIELD], kind);
}

#[test]
fn only_a_provider_account_the_hub_stores_can_be_given() {
    let linked = managed(TestNode::local(Arc::default()));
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
fn an_unknown_node_has_no_hub_provider_accounts() {
    let rig = Rig::start();

    assert_eq!(read(&rig, "no-such-node").status, StatusCode::NOT_FOUND);
}

#[test]
fn sharing_a_consumer_subscription_with_a_second_node_warns() {
    let linked = managed(TestNode::local(Arc::default()));
    vault(&linked.rig);
    let second = TestNode::local(Arc::default());
    let open = second.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &second, &open);
    let first = read(&linked.rig, &linked.id);
    let given = put(&linked.rig, &linked.id, Some(&etag(&first)), work());
    let body: Value = serde_json::from_str(&given.body).unwrap();
    assert!(warnings(&body).is_empty(), "{body}");

    let shared = put(&linked.rig, &second.id(), Some(&etag(&given)), work());

    let body: Value = serde_json::from_str(&shared.body).unwrap();
    assert_eq!(warnings(&body).len(), 1, "{body}");
}

/// The warnings a listing shows, each under the provider account it concerns.
fn warnings(listing: &Value) -> Vec<&str> {
    listing[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|provider_account| provider_account[WARNING_FIELD].as_str())
        .collect()
}

/// The hub's id, as the node pinned it.
pub(super) fn hub_id(linked: &Linked) -> String {
    linked.node.trust.list().unwrap().pop().unwrap().id
}

pub(super) fn leases(linked: &Linked) -> Arc<HubLeases> {
    Arc::clone(linked.node.store.as_ref().unwrap().hub_leases())
}

pub(super) fn work_name() -> ProviderAccountName {
    ProviderAccountName::new(WORK).unwrap()
}

/// Gives the node `work` and waits until it holds the hub's lease.
pub(super) fn leased() -> Linked {
    let linked = managed(TestNode::local(Arc::default()).with_store());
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
                refresh_expires: None,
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

/// The node keeps the names of the provider accounts it may use on disk, and what
/// the hub lent it in memory only: no token reaches any file of its state.
#[test]
fn a_node_leases_its_hub_provider_accounts_and_keeps_no_secret_on_disk() {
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
fn taking_a_provider_account_off_a_node_withdraws_its_lease() {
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

/// A node's quota reading of a hub provider account reaches the hub, which shows it
/// as that node's, beside the provider account, never added to another's.
#[test]
fn a_nodes_quota_reading_shows_on_the_hub_as_its_own() {
    let linked = leased();
    let reading = StoredProviderAccountHealth {
        provider: SUBSCRIPTION_PROVIDER.to_owned(),
        provider_account: WORK.to_owned(),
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
        fleet()[PROVIDER_ACCOUNTS_FIELD]
            .as_array()
            .unwrap()
            .iter()
            .any(|provider_account| {
                provider_account[READINGS_FIELD]
                    .as_array()
                    .is_some_and(|readings| !readings.is_empty())
            })
    });
    let body = fleet();
    let work = body[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider_account| provider_account["provider_account"] == WORK)
        .unwrap();
    assert_eq!(work["nodes"], json!([linked.id]));
    assert_eq!(work[READINGS_FIELD][0]["node"], linked.id.as_str());
    assert_eq!(
        work[READINGS_FIELD][0]["windows"][0]["config_name"],
        WindowKind::FiveHour.label()
    );
    assert_eq!(
        work[READINGS_FIELD][0]["windows"][0]["used_percent"],
        json!(USED_PERCENT)
    );
    let node: Value = serde_json::from_str(&read(&linked.rig, &linked.id).body).unwrap();
    let listed = node[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider_account| provider_account["provider_account"] == WORK)
        .unwrap();
    assert_eq!(listed["usage"]["node"], linked.id.as_str());
}

/// A node that asks for a provider account the hub gave only another node, as a
/// node that lies about its list would, is refused.
#[test]
fn a_lease_of_another_nodes_provider_account_is_refused() {
    let linked = leased();
    let other = TestNode::local(Arc::default());
    let open = other.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &other, &open);
    let listed = read(&linked.rig, &other.id());
    let spare = json!([{ "provider": KEY_PROVIDER, "provider_account": SPARE }]);
    put(&linked.rig, &other.id(), Some(&etag(&listed)), spare);

    let refused = leases(&linked)
        .lease(
            &hub_id(&linked),
            KEY_PROVIDER,
            &ProviderAccountName::new(SPARE).unwrap(),
            None,
        )
        .unwrap_err();

    assert!(
        refused.to_string().contains(LEASE_NOT_ASSIGNED),
        "{refused}"
    );
}

/// A node that starts while its hub is offline still lists the provider accounts it
/// was given, with nothing lent, so its own provider accounts serve instead.
#[test]
fn a_node_restarted_with_its_hub_offline_lists_its_hub_provider_accounts_unleased() {
    let linked = leased();
    let (root, hub) = (linked.node.root().to_path_buf(), hub_id(&linked));

    let restarted = HubLeases::open(&root.canonicalize().unwrap(), managers_of(&linked)).unwrap();

    let assigned = restarted.assigned();
    assert_eq!(assigned.len(), 1);
    assert_eq!(assigned[0].provider_account, work_name());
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

/// A provider account the hub renamed keeps its lease, which the node takes
/// over to the new name, unless its key was replaced too.
#[test_case(KEY, false ; "same_key")]
#[test_case(MOVED_KEY, true ; "replaced_key")]
fn a_renamed_provider_account_is_revoked_only_with_a_new_key(key: &str, revoked: bool) {
    let lending = |name: &str, key: &str| Lending {
        provider_accounts: vec![HubProviderAccount {
            provider: KEY_PROVIDER.to_owned(),
            provider_account: name.to_owned(),
            kind: WireKind::ApiKey,
            origin: Some(ORIGIN.to_owned()),
        }],
        keys: [((KEY_PROVIDER.to_owned(), name.to_owned()), key.to_owned())].into(),
        ..Lending::default()
    };
    let after = lending(SPARE, key);

    let told = lending_changes(&lending(WORK, KEY), &after);

    let revoke = ControlMessage::LeaseRevoked {
        resource: LeaseResource::ProviderAccount,
        provider: KEY_PROVIDER.to_owned(),
        name: WORK.to_owned(),
    };
    let expected = match revoked {
        true => vec![revoke, after.told()],
        false => vec![after.told()],
    };
    assert_eq!(told, expected);
}

/// The accounts of a provider the hub renamed keep their leases, which the
/// node takes over to the new slug, unless a key was replaced too or the
/// new slug comes with another provider's origin.
#[test_case(ORIGIN, KEY, false ; "same_origin_and_key")]
#[test_case(ORIGIN, MOVED_KEY, true ; "replaced_key")]
#[test_case(OTHER_ORIGIN, KEY, true ; "another_origin")]
fn a_renamed_providers_accounts_are_revoked_only_with_a_new_key_or_origin(
    origin: &str,
    key: &str,
    revoked: bool,
) {
    let lending = |slug: &str, origin: &str, key: &str| Lending {
        provider_accounts: vec![HubProviderAccount {
            provider: slug.to_owned(),
            provider_account: WORK.to_owned(),
            kind: WireKind::ApiKey,
            origin: Some(slug.to_owned()),
        }],
        providers: vec![HubProvider {
            slug: slug.to_owned(),
            origin: Some(origin.to_owned()),
            ..told(&ninfer()).unwrap()
        }],
        keys: [((slug.to_owned(), WORK.to_owned()), key.to_owned())].into(),
        ..Lending::default()
    };
    let after = lending(RENAMED_NINFER, origin, key);

    let changes = lending_changes(&lending(NINFER, ORIGIN, KEY), &after);

    let revoke = ControlMessage::LeaseRevoked {
        resource: LeaseResource::ProviderAccount,
        provider: NINFER.to_owned(),
        name: WORK.to_owned(),
    };
    let expected = match revoked {
        true => vec![revoke, after.told()],
        false => vec![after.told()],
    };
    assert_eq!(changes, expected);
}

/// A node upgraded from a build that kept its list under an earlier name
/// still lists what its hub gave it.
#[test_case(RETIRED_NODE_FILE ; "credentials")]
#[test_case(OLDEST_NODE_FILE ; "accounts")]
fn a_node_upgraded_from_an_earlier_file_name_keeps_its_hub_provider_accounts(retired: &str) {
    let linked = leased();
    let root = linked.node.root().canonicalize().unwrap();
    fs::rename(root.join(NODE_FILE), root.join(retired)).unwrap();

    let restarted = HubLeases::open(&root, managers_of(&linked)).unwrap();

    let assigned = restarted.assigned();
    assert_eq!(assigned.len(), 1);
    assert_eq!(assigned[0].provider_account, work_name());
    assert!(!root.join(retired).exists());
}

/// A hub upgraded from a development build that named provider accounts
/// credentials keeps what it gave its nodes, and a file already under the new
/// name wins.
#[test_case(false ; "renamed")]
#[test_case(true ; "new_name_already_taken")]
fn a_hub_upgraded_from_the_credentials_file_keeps_what_it_gave(taken: bool) {
    let dir = TempDir::new().unwrap();
    let (retired, current) = (dir.path().join(RETIRED_HUB_FILE), dir.path().join(HUB_FILE));
    fs::write(&retired, RETIRED_CONTENT).unwrap();
    if taken {
        fs::write(&current, CURRENT_CONTENT).unwrap();
    }

    HubProviderAccountsStore::open(dir.path()).unwrap();

    let expected = if taken {
        CURRENT_CONTENT
    } else {
        RETIRED_CONTENT
    };
    assert_eq!(fs::read_to_string(&current).unwrap(), expected);
    assert_eq!(retired.exists(), taken);
}

#[test]
fn a_revoked_node_loses_its_hub_provider_accounts() {
    let linked = managed(TestNode::local(Arc::default()));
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
    let kept = fs::read_to_string(root.join(SERVE_DIRECTORY).join(HUB_FILE)).unwrap();
    assert!(!kept.contains(&linked.id), "{kept}");
}

/// A node that handed management away and back while the hub did not
/// hear it, as while the hub was offline, starts a new tenure: the hub
/// drops what it gave the node in the old one, and the node holds none of
/// it.
#[test]
fn a_hand_over_and_back_the_hub_never_saw_drops_the_old_provider_accounts() {
    let linked = leased();
    let (leases, hub) = (leases(&linked), hub_id(&linked));
    eventually(NEVER_SET, || {
        linked
            .node
            .trust
            .set_management(&hub, Management::OptedOut)
            .is_ok()
    });

    manage(&linked.rig, &linked.node, &linked.open);

    eventually(NEVER_WITHDRAWN, || {
        assigned(&read(&linked.rig, &linked.id)).is_empty()
            && leases
                .held(&hub, SUBSCRIPTION_PROVIDER, &work_name())
                .is_none()
            && leases.assigned().is_empty()
    });
}

/// A hub may give its provider accounts only to a node that lets it manage it.
#[test]
fn a_node_the_hub_does_not_manage_is_given_no_hub_provider_accounts() {
    let linked = Linked::start(Arc::default());
    vault(&linked.rig);
    let listed = read(&linked.rig, &linked.id);
    let body: Value = serde_json::from_str(&listed.body).unwrap();
    assert_eq!(body[MANAGED_FIELD], false, "{body}");

    let refused = put(&linked.rig, &linked.id, Some(&etag(&listed)), work());

    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.body);
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body[KIND_FIELD], NOT_MANAGING_KIND);
}

/// Once the node no longer lets the hub manage it, the hub lends nothing
/// more, takes the provider accounts off the node, and the node drops what it held.
#[test]
fn handing_management_away_withdraws_every_hub_provider_account() {
    let linked = leased();
    let (leases, hub) = (leases(&linked), hub_id(&linked));

    tell_management(
        &linked.rig,
        &linked.node,
        &linked.open,
        Management::OptedOut,
    );

    eventually(NEVER_WITHDRAWN, || {
        leases
            .held(&hub, SUBSCRIPTION_PROVIDER, &work_name())
            .is_none()
            && leases.assigned().is_empty()
    });
    let refused = leases
        .lease(&hub, SUBSCRIPTION_PROVIDER, &work_name(), None)
        .unwrap_err();
    assert!(
        refused.to_string().contains(LEASE_NOT_MANAGING),
        "{refused}"
    );
    let listed = read(&linked.rig, &linked.id);
    assert!(assigned(&listed).is_empty(), "{}", listed.body);
}

/// Caudra's Copilot provider signs every request with the GitHub token,
/// so a hub never lends one it did not get through its own sign-in.
#[test]
fn an_imported_copilot_token_is_never_given_to_a_node() {
    let linked = managed(TestNode::local(Arc::default()));
    store(&linked.rig, COPILOT, WORK, key(KEY));
    let listed = read(&linked.rig, &linked.id);
    let body: Value = serde_json::from_str(&listed.body).unwrap();
    assert_eq!(
        body[PROVIDER_ACCOUNTS_FIELD][0][LEASABLE_FIELD], false,
        "{body}"
    );

    let refused = put(
        &linked.rig,
        &linked.id,
        Some(&etag(&listed)),
        json!([{ "provider": COPILOT, "provider_account": WORK }]),
    );

    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body[KIND_FIELD], NOT_LEASABLE_KIND);
}

fn signed_in_copilot() -> StoredSecret {
    StoredSecret::ApiKey(ProviderCredentials {
        api_key: KEY.into(),
        host: Some(ENTERPRISE_HOST.into()),
        origin: Some(KeyOrigin::DeviceSignIn {
            scope: COPILOT_SCOPE.into(),
        }),
    })
}

/// A Copilot token the hub's own GitHub sign-in got is lent with its
/// enterprise host, held in the node's memory only, and lending the
/// provider account to a second node warns that both use one subscription.
#[test]
fn a_signed_in_copilot_provider_account_is_lent_in_memory_and_sharing_it_warns() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    store(&linked.rig, COPILOT_ENTERPRISE, WORK, signed_in_copilot());
    let given = json!([{ "provider": COPILOT_ENTERPRISE, "provider_account": WORK }]);
    let listed = read(&linked.rig, &linked.id);
    let body: Value = serde_json::from_str(&listed.body).unwrap();
    assert_eq!(
        body[PROVIDER_ACCOUNTS_FIELD][0][LEASABLE_FIELD], true,
        "{body}"
    );

    let lent = put(&linked.rig, &linked.id, Some(&etag(&listed)), given.clone());

    assert_eq!(lent.status, StatusCode::OK, "{}", lent.body);
    let (leases, hub) = (leases(&linked), hub_id(&linked));
    eventually(NEVER_LEASED, || {
        leases.held(&hub, COPILOT_ENTERPRISE, &work_name())
            == Some(Lease::ApiKey {
                key: KEY.into(),
                host: Some(ENTERPRISE_HOST.into()),
            })
    });
    for (path, bytes) in files_under(linked.node.root()) {
        assert!(
            !String::from_utf8_lossy(&bytes).contains(KEY),
            "the token in {}",
            path.display()
        );
    }
    let second = TestNode::local(Arc::default());
    let open = second.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &second, &open);
    let shared = put(&linked.rig, &second.id(), Some(&etag(&lent)), given);
    let body: Value = serde_json::from_str(&shared.body).unwrap();
    assert!(
        warnings(&body)
            .iter()
            .any(|warning| warning.contains(COPILOT_WARNING_NAMES)),
        "{body}"
    );
}

/// A key replaced in the hub's store withdraws what the node held of the
/// old one, and the node is lent the new one.
#[test]
fn a_replaced_key_withdraws_the_old_lease() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    vault(&linked.rig);
    let listed = read(&linked.rig, &linked.id);
    put(
        &linked.rig,
        &linked.id,
        Some(&etag(&listed)),
        json!([{ "provider": KEY_PROVIDER, "provider_account": SPARE }]),
    );
    let (leases, hub, spare) = (
        leases(&linked),
        hub_id(&linked),
        ProviderAccountName::new(SPARE).unwrap(),
    );
    let holds = |expected: &str| {
        leases.held(&hub, KEY_PROVIDER, &spare)
            == Some(Lease::ApiKey {
                key: expected.into(),
                host: None,
            })
    };
    eventually(NEVER_LEASED, || holds(KEY));

    store(&linked.rig, KEY_PROVIDER, SPARE, key(ROTATED_KEY));
    linked
        .rig
        .hub
        .server
        .links()
        .unwrap()
        .hub_provider_accounts
        .vault_changed();

    eventually(NEVER_ROTATED, || holds(ROTATED_KEY));
}

fn long_named(index: usize) -> ProviderAccountName {
    let name = format!("a{index:0>width$}", width = LONG_NAME_BYTES - 1);
    ProviderAccountName::new(name).unwrap()
}

/// A node's list must fit in one control message, or its link would close
/// each time it opened: a list one provider account too long is refused, and the
/// longest that fits reaches the node whole.
#[test]
fn a_nodes_list_is_bounded_by_one_control_message() {
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let assignments = |count: usize| -> Vec<Assignment> {
        (0..count)
            .map(|index| Assignment {
                provider: KEY_PROVIDER.to_owned(),
                provider_account: long_named(index),
                keyless: false,
            })
            .collect()
    };
    let exports = Exports::read().unwrap();
    let most = (1..)
        .find(|count| {
            !fits(
                &assignments(*count),
                &exports,
                Vec::new(),
                Vec::new(),
                Vec::new(),
            )
        })
        .unwrap()
        - 1;
    for index in 0..=most {
        store(
            &linked.rig,
            KEY_PROVIDER,
            long_named(index).as_str(),
            key(KEY),
        );
    }
    let as_json = |count: usize| serde_json::to_value(assignments(count)).unwrap();
    let listed = read(&linked.rig, &linked.id);

    let refused = put(
        &linked.rig,
        &linked.id,
        Some(&etag(&listed)),
        as_json(most + 1),
    );
    assert_eq!(
        refused.status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        refused.body
    );
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body[KIND_FIELD], TOO_MANY_KIND);
    assert!(body[LIMIT_FIELD].as_u64().is_some(), "{body}");

    let given = put(&linked.rig, &linked.id, Some(&etag(&listed)), as_json(most));
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    let leases = leases(&linked);
    eventually(NEVER_TOLD, || leases.assigned().len() == most);
    let encoded = ControlMessage::HubLending {
        tenure: linked
            .node
            .trust
            .managing_hub(now_ms())
            .unwrap()
            .map(|(_, enrollment)| enrollment.tenure().clone()),
        provider_accounts: assignments(most)
            .into_iter()
            .map(|held| HubProviderAccount {
                provider: held.provider,
                provider_account: held.provider_account.to_string(),
                kind: WireKind::ApiKey,
                origin: None,
            })
            .collect(),
        providers: Vec::new(),
        endpoints: Vec::new(),
        mcp: Vec::new(),
        variables: Vec::new(),
    };
    assert!(encoded.encode().is_ok());
}

/// A provider that answers the hub's own read of a stored provider account's quota
/// with `Ok` limits, `Ok(None)` for none, or `Err` with a status, and
/// keeps the credential each read was given. A gated one answers only once
/// the test opens its gate.
struct ProviderQuota {
    answer: Mutex<Result<Option<ProviderUsage>, u16>>,
    asked: Mutex<Vec<ResolvedProviderAccount>>,
    gate: Mutex<Option<Receiver<()>>>,
}

impl ProviderQuota {
    fn answering(answer: Result<Option<ProviderUsage>, u16>) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(answer),
            asked: Mutex::default(),
            gate: Mutex::default(),
        })
    }

    fn gated(answer: Result<Option<ProviderUsage>, u16>) -> (Arc<Self>, Sender<()>) {
        let (open, gate) = mpsc::channel();
        let source = Self::answering(answer);
        *source.gate.lock().unwrap() = Some(gate);
        (source, open)
    }

    fn asked(&self) -> Vec<ResolvedProviderAccount> {
        self.asked.lock().unwrap().clone()
    }
}

impl PoolSource for ProviderQuota {
    fn pools(&self) -> Vec<ProviderPool> {
        Vec::new()
    }

    fn editable(&self, _: &StateDir) -> Result<Editable, PoolChangeError> {
        Err(PoolChangeError::Stale)
    }

    fn read_quota(&self, _: &str, _: &str) -> Result<(), AgentError> {
        Ok(())
    }

    fn read_vault_quota(
        &self,
        provider_account: &ResolvedProviderAccount,
    ) -> Result<Option<ProviderUsage>, AgentError> {
        self.asked.lock().unwrap().push(provider_account.clone());
        if let Some(gate) = self.gate.lock().unwrap().as_ref() {
            gate.recv().unwrap();
        }
        self.answer
            .lock()
            .unwrap()
            .clone()
            .map_err(|status| AgentError::api(status, PROVIDER_ANSWER.to_owned()))
    }

    fn tell_hub(&self, _: &str, _: &str) -> Result<(), AgentError> {
        Ok(())
    }

    fn change(
        &self,
        _: &StateDir,
        _: &str,
        _: &str,
        _: &PoolChange,
    ) -> Result<PoolChanged, PoolChangeError> {
        Err(PoolChangeError::Stale)
    }

    fn change_across(
        &self,
        _: &StateDir,
        _: &str,
        _: &[String],
    ) -> Result<String, PoolChangeError> {
        Err(PoolChangeError::Stale)
    }

    fn rename(
        &self,
        _: &StateDir,
        _: &str,
        _: &str,
        _: &ProviderAccountName,
        _: &ProviderAccountName,
    ) -> Result<String, PoolChangeError> {
        Err(PoolChangeError::Stale)
    }
}

fn usage(limits: Vec<UsageLimit>) -> ProviderUsage {
    ProviderUsage { plan: None, limits }
}

fn five_hours_used_limit() -> UsageLimit {
    UsageLimit {
        label: WindowKind::FiveHour.label(),
        percentage: Some(USED_PERCENT as u32),
        reset_at: None,
        detail: None,
        window: Some(WindowKind::FiveHour),
        length_secs: None,
    }
}

fn credits_limit() -> UsageLimit {
    UsageLimit {
        label: CREDITS_LABEL.to_owned(),
        percentage: None,
        reset_at: None,
        detail: Some(CREDITS_DETAIL.to_owned()),
        window: None,
        length_secs: None,
    }
}

fn five_hours_used() -> ProviderUsage {
    usage(vec![five_hours_used_limit()])
}

fn reading_hub(source: Arc<ProviderQuota>) -> Rig {
    Rig::around(TestServer::start_with_access(Access {
        provider_accounts: Some(source),
        ..Access::default()
    }))
}

fn fleet(rig: &Rig) -> Value {
    serde_json::from_str(&rig.send(Method::GET, FLEET_PATH, None).body).unwrap()
}

fn hub_reading(rig: &Rig, provider: &str) -> Value {
    fleet(rig)[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider_account| provider_account["provider"] == provider)
        .unwrap()[HUB_READING_FIELD]
        .clone()
}

fn refresh_and_wait(rig: &Rig) {
    let refreshed = rig.send(Method::POST, FLEET_REFRESH_PATH, None);
    assert_eq!(refreshed.status, StatusCode::ACCEPTED, "{}", refreshed.body);
    eventually(NEVER_READ_ITSELF, || fleet(rig)[REFRESHING_FIELD] == false);
}

#[test_case(Ok(Some(five_hours_used())), json!({"reading": false, "state": "read", "stale": false, "windows": [{"config_name": WindowKind::FiveHour.config_name(), "label": WindowKind::FiveHour.label(), "used_percent": USED_PERCENT}]}) ; "read")]
#[test_case(Ok(Some(usage(vec![five_hours_used_limit(), credits_limit()]))), json!({"reading": false, "state": "read", "stale": false, "windows": [{"config_name": WindowKind::FiveHour.config_name(), "label": WindowKind::FiveHour.label(), "used_percent": USED_PERCENT}], "notes": [{"label": CREDITS_LABEL, "detail": CREDITS_DETAIL}]}) ; "read_with_credits")]
#[test_case(Ok(Some(usage(vec![credits_limit()]))), json!({"reading": false, "state": "read", "stale": false, "windows": [], "notes": [{"label": CREDITS_LABEL, "detail": CREDITS_DETAIL}]}) ; "credits_alone")]
#[test_case(Ok(Some(usage(Vec::new()))), json!({"reading": false, "state": "unsupported"}) ; "no_limits")]
#[test_case(Ok(None), json!({"reading": false, "state": "unsupported"}) ; "unsupported")]
#[test_case(Err(UNAUTHORIZED), json!({"reading": false, "state": "failed", "reason": SIGN_IN_REFUSED, "sign_in_refused": true}) ; "refused")]
#[test_case(Err(SERVER_ERROR), json!({"reading": false, "state": "failed", "reason": format!("The provider answered with HTTP status {SERVER_ERROR}.")}) ; "failed_for_another_reason")]
fn a_refresh_reads_a_stored_subscription_with_no_node_linked(
    answer: Result<Option<ProviderUsage>, u16>,
    expected: Value,
) {
    let logs = capture_logs();
    let rig = reading_hub(ProviderQuota::answering(answer));
    vault(&rig);
    assert_eq!(
        hub_reading(&rig, SUBSCRIPTION_PROVIDER)[STATE_FIELD],
        NOT_READ
    );
    assert_eq!(hub_reading(&rig, KEY_PROVIDER), Value::Null);

    refresh_and_wait(&rig);

    let mut reading = hub_reading(&rig, SUBSCRIPTION_PROVIDER);
    if let Some(read) = reading.as_object_mut() {
        read.remove("observed_at_ms");
    }
    assert_eq!(reading, expected);
    let body = rig.send(Method::GET, FLEET_PATH, None).body;
    assert!(!body.contains(PROVIDER_ANSWER), "{body}");
    assert!(!logs.text().contains(PROVIDER_ANSWER), "{}", logs.text());
}

/// The hub reads the subscription its own store holds, never a same-named
/// one in the store this process routes from, renews it there, and records
/// nothing a pool or the persisted health would see.
#[test]
fn a_refresh_reads_the_hubs_own_store_and_records_no_health() {
    let source = ProviderQuota::answering(Ok(Some(five_hours_used())));
    let rig = reading_hub(Arc::clone(&source));
    vault(&rig);
    let routed = StateDir::resolve().unwrap();
    let id = ProviderAccountId::new(SUBSCRIPTION_PROVIDER, work_name());
    save_provider_account(
        &routed,
        &id,
        &StoredProviderAccount {
            secret: StoredSecret::OAuth(OAuthTokens {
                access: DECOY_ACCESS.into(),
                refresh: DECOY_ACCESS.into(),
                expires: u64::MAX,
                refresh_expires: None,
                account_id: None,
            }),
            identity: AccountIdentity::default(),
            created_at: CREATED_AT,
        },
    )
    .unwrap();
    let health = || {
        (
            load_provider_account_health(&rig.hub.state_dir).unwrap(),
            load_provider_account_health(&routed).unwrap(),
        )
    };
    let before = health();

    refresh_and_wait(&rig);

    let asked = source.asked();
    let [provider_account] = asked.as_slice() else {
        panic!("{} reads", asked.len());
    };
    let CredentialSource::StoredAt(store) = &provider_account.source else {
        panic!("read from {:?}", provider_account.source);
    };
    let renewed_from = load_provider_account(store, &id).unwrap().unwrap().secret;
    for secret in [provider_account.secret.clone(), renewed_from.into()] {
        assert!(
            matches!(secret, ProviderAccountSecret::OAuth(tokens) if tokens.access == ACCESS),
            "not the hub's own provider account"
        );
    }
    assert_eq!(health(), before);
}

#[test]
fn simultaneous_refreshes_share_one_scan_that_the_list_shows_until_it_ends() {
    let (source, open) = ProviderQuota::gated(Ok(Some(five_hours_used())));
    let rig = reading_hub(Arc::clone(&source));
    vault(&rig);

    let first = rig.send(Method::POST, FLEET_REFRESH_PATH, None);
    eventually(NEVER_READ_ITSELF, || source.asked().len() == 1);
    let second = rig.send(Method::POST, FLEET_REFRESH_PATH, None);
    let during = fleet(&rig);
    open.send(()).unwrap();

    assert_eq!(
        (first.status, second.status),
        (StatusCode::ACCEPTED, StatusCode::ACCEPTED)
    );
    assert_eq!(during[REFRESHING_FIELD], true);
    eventually(NEVER_READ_ITSELF, || fleet(&rig)[REFRESHING_FIELD] == false);
    assert_eq!(source.asked().len(), 1);
}

/// Opening the page again within a minute of a reading asks no provider.
#[test]
fn a_refresh_within_a_minute_of_the_last_reading_asks_no_provider_again() {
    let source = ProviderQuota::answering(Ok(Some(five_hours_used())));
    let rig = reading_hub(Arc::clone(&source));
    vault(&rig);

    refresh_and_wait(&rig);
    refresh_and_wait(&rig);

    assert_eq!(source.asked().len(), 1);
}

/// Only windows hold the next refresh off: one right after a failed read
/// asks the provider again.
#[test]
fn a_refresh_right_after_a_failed_read_asks_the_provider_again() {
    let source = ProviderQuota::answering(Err(UNAUTHORIZED));
    let rig = reading_hub(Arc::clone(&source));
    vault(&rig);
    refresh_and_wait(&rig);
    *source.answer.lock().unwrap() = Ok(Some(five_hours_used()));

    refresh_and_wait(&rig);

    assert_eq!(source.asked().len(), 2);
    assert_eq!(
        hub_reading(&rig, SUBSCRIPTION_PROVIDER)[STATE_FIELD],
        READ_STATE
    );
}

/// A refresh asks only the managed nodes that may use one of the hub's
/// subscriptions now: a key or a keyless provider has no quota to read.
#[test]
fn a_refresh_asks_only_the_nodes_that_may_use_a_hub_subscription() {
    let subscription = Assignment {
        provider: SUBSCRIPTION_PROVIDER.to_owned(),
        provider_account: work_name(),
        keyless: false,
    };
    let assigned = BTreeMap::from([
        (LEASED_NODE.to_owned(), vec![subscription.clone()]),
        (
            KEY_PROVIDER.to_owned(),
            vec![Assignment {
                provider: KEY_PROVIDER.to_owned(),
                provider_account: ProviderAccountName::new(SPARE).unwrap(),
                keyless: false,
            }],
        ),
        (
            DEFINED.to_owned(),
            vec![Assignment {
                provider: DEFINED.to_owned(),
                provider_account: ProviderAccountName::new(KEYLESS_PROVIDER_ACCOUNT).unwrap(),
                keyless: true,
            }],
        ),
    ]);

    assert_eq!(lessees(assigned, &[subscription]), [LEASED_NODE]);
}

#[test]
fn a_refresh_asks_at_most_four_nodes_at_once() {
    let started = AtomicUsize::new(0);
    let gate = Semaphore::new(0);
    let nodes = (0..MANY_NODES).map(|node| node.to_string()).collect();
    let (started_ref, gate_ref) = (&started, &gate);

    future::block_on(async {
        let mut asking = pin!(ask_each(nodes, move |_| async move {
            started_ref.fetch_add(1, Ordering::SeqCst);
            drop(gate_ref.acquire().await.unwrap());
        }));
        assert!(future::poll_once(&mut asking).await.is_none());
        assert_eq!(started.load(Ordering::SeqCst), NODES_AT_ONCE);
        gate.add_permits(MANY_NODES);
        asking.await;
    });

    assert_eq!(started.load(Ordering::SeqCst), MANY_NODES);
}

/// A node given a subscription it never leased has no reading to take, so
/// a refresh asks only the node that borrowed it.
#[test]
fn a_refresh_asks_only_a_node_that_holds_a_subscriptions_lease() {
    let rig = reading_hub(ProviderQuota::answering(Ok(None)));
    vault(&rig);
    let leased = Arc::new(Probe::default());
    let linked = Linked::around(rig, TestNode::probing(Arc::clone(&leased)));
    manage(&linked.rig, &linked.node, &linked.open);
    let idle = Arc::new(Probe::default());
    let other = TestNode::probing(Arc::clone(&idle));
    let open = other.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &other, &open);
    borrow_work(&linked.rig, &linked.id);
    let listed = read(&linked.rig, &other.id());
    let given = put(&linked.rig, &other.id(), Some(&etag(&listed)), work());
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);

    refresh_and_wait(&linked.rig);

    eventually(NEVER_ASKED_NODE, || {
        leased.asked(PROVIDER_ACCOUNTS_REFRESH_PATH) == 1
    });
    assert_eq!(idle.asked(PROVIDER_ACCOUNTS_REFRESH_PATH), 0);
}

/// Gives node `id` `work` and lends it, as its first use of the provider account does.
fn borrow_work(rig: &Rig, id: &str) {
    let listed = read(rig, id);
    let given = put(rig, id, Some(&etag(&listed)), work());
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    let links = Arc::clone(rig.hub.server.links().unwrap());
    let lent = lend(&links, id, SUBSCRIPTION_PROVIDER, WORK, None, None);
    assert!(matches!(lent, LeaseOutcome::Granted { .. }), "{lent:?}");
}

/// A second refresh while the nodes the first asked have not answered
/// joins it, though the hub's own read is over: no node is asked twice.
#[test]
fn a_refresh_holds_its_claim_until_every_node_it_asked_answered() {
    let rig = reading_hub(ProviderQuota::answering(Ok(None)));
    vault(&rig);
    let (first, first_gate) = Probe::gated();
    let linked = Linked::around(rig, TestNode::probing(Arc::clone(&first)));
    manage(&linked.rig, &linked.node, &linked.open);
    let (second, second_gate) = Probe::gated();
    let other = TestNode::probing(Arc::clone(&second));
    let open = other.pair(&linked.rig.invite()).unwrap();
    manage(&linked.rig, &other, &open);
    borrow_work(&linked.rig, &linked.id);
    borrow_work(&linked.rig, &other.id());
    let probes = [&first, &second];
    let asked = || probes.map(|probe| probe.asked(PROVIDER_ACCOUNTS_REFRESH_PATH));

    let started = linked.rig.send(Method::POST, FLEET_REFRESH_PATH, None);
    eventually(NEVER_ASKED_NODE, || asked() == [1, 1]);
    eventually(NEVER_READ_ITSELF, || {
        hub_reading(&linked.rig, SUBSCRIPTION_PROVIDER)[STATE_FIELD] == UNSUPPORTED_STATE
    });
    let during = fleet(&linked.rig)[REFRESHING_FIELD].clone();
    let joined = linked.rig.send(Method::POST, FLEET_REFRESH_PATH, None);
    for gate in [first_gate, second_gate] {
        gate.add_permits(MANY_NODES);
    }

    assert_eq!(
        (started.status, joined.status),
        (StatusCode::ACCEPTED, StatusCode::ACCEPTED)
    );
    assert_eq!(during, true);
    eventually(NEVER_READ_ITSELF, || {
        fleet(&linked.rig)[REFRESHING_FIELD] == false
    });
    assert_eq!(asked(), [1, 1]);
}

fn reading(observed_at_ms: u64) -> NodeReading {
    NodeReading {
        node: LEASED_NODE.to_owned(),
        observed_at_ms,
        windows: Vec::new(),
    }
}

/// A refresh waits on each node it asked until that node reports, says it
/// will not, or the deadline passes, whichever comes first.
#[test]
fn a_refresh_awaits_each_node_it_asked_until_it_reports_or_the_deadline_passes() {
    let dir = TempDir::new().unwrap();
    let store = HubProviderAccountsStore::open(dir.path()).unwrap();
    let now = Instant::now();
    let until = now + REPORT_WITHIN;
    let nodes = [LEASED_NODE.to_owned(), IDLE_NODE.to_owned()];

    store.await_reports(&nodes, until);
    let asked = store.awaiting_reports(now);
    store.note_reading(
        LEASED_NODE,
        Assignment {
            provider: SUBSCRIPTION_PROVIDER.to_owned(),
            provider_account: work_name(),
            keyless: false,
        },
        reading(CREATED_AT),
    );
    let one_reported = store.awaiting_reports(now);
    let past_deadline = store.awaiting_reports(until);
    store.stop_awaiting(IDLE_NODE);
    let both_settled = store.awaiting_reports(now);

    assert_eq!(
        (asked, one_reported, past_deadline, both_settled),
        (true, true, false, false)
    );
}

/// A node's `202` says only that it started reading, so the list shows the
/// refresh under way until the node reports what it read.
#[test]
fn a_refresh_shows_as_under_way_until_the_node_it_asked_reports() {
    let logs = capture_logs();
    let rig = reading_hub(ProviderQuota::answering(Ok(None)));
    vault(&rig);
    let probe = Probe::accepting();
    let linked = Linked::around(rig, TestNode::probing(Arc::clone(&probe)));
    manage(&linked.rig, &linked.node, &linked.open);
    borrow_work(&linked.rig, &linked.id);

    let refreshed = linked.rig.send(Method::POST, FLEET_REFRESH_PATH, None);
    eventually(NEVER_ASKED_NODE, || {
        audited(&logs).is_some_and(|line| line.contains(ACCEPTED_STATUS))
    });
    eventually(NEVER_READ_ITSELF, || {
        hub_reading(&linked.rig, SUBSCRIPTION_PROVIDER)[STATE_FIELD] == UNSUPPORTED_STATE
    });
    let before = fleet(&linked.rig)[REFRESHING_FIELD].clone();
    linked
        .open
        .link
        .control()
        .send(ControlMessage::QuotaReading {
            provider: SUBSCRIPTION_PROVIDER.to_owned(),
            provider_account: WORK.to_owned(),
            observed_at_ms: now_ms(),
            windows: Vec::new(),
        })
        .unwrap();

    assert_eq!(refreshed.status, StatusCode::ACCEPTED);
    assert_eq!(before, true);
    eventually(NEVER_READ, || fleet(&linked.rig)[REFRESHING_FIELD] == false);
}

/// The hub's audit of the last request that asked a node to read its
/// quota.
fn audited(logs: &LogCapture) -> Option<String> {
    logs.text()
        .lines()
        .rfind(|line| line.contains(MANAGED_A_NODE) && line.contains(REFRESH_OPERATION))
        .map(str::to_owned)
}

/// A node too slow to start reading is audited as a gateway timeout, for
/// the user who asked, and no longer awaited.
#[test]
fn a_node_too_slow_to_start_reading_is_audited_as_a_timeout() {
    let logs = capture_logs();
    let source = ProviderQuota::answering(Ok(None));
    let rig = Rig::around(TestServer::start_with_access(Access {
        provider_accounts: Some(source),
        node_deadlines: Some(NodeDeadlines {
            ask: Duration::ZERO,
            report: REPORT_WITHIN,
        }),
        ..Access::default()
    }));
    vault(&rig);
    let (probe, gate) = Probe::gated();
    let linked = Linked::around(rig, TestNode::probing(Arc::clone(&probe)));
    manage(&linked.rig, &linked.node, &linked.open);
    borrow_work(&linked.rig, &linked.id);

    refresh_and_wait(&linked.rig);
    gate.add_permits(MANY_NODES);

    let line = audited(&logs).expect(NEVER_ASKED_NODE);
    assert!(line.contains(TIMEOUT_STATUS), "{line}");
    assert!(line.contains(&linked.id), "{line}");
    let device = linked.rig.hub.device_id(&linked.rig.token);
    assert!(line.contains(&device), "{line}");
}

pub(super) fn add_provider(rig: &Rig, base_url: &str) -> Reply {
    rig.send(
        Method::POST,
        HUB_PROVIDERS_PATH,
        Some(json!({ "name": DEFINED, "protocol": DEFINED_PROTOCOL, "base_url": base_url })),
    )
}

fn fleet_provider_account(rig: &Rig, provider: &str) -> Value {
    fleet(rig)[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider_account| provider_account["provider"] == provider)
        .cloned()
        .unwrap_or_default()
}

/// A keyless custom provider the hub adds lists as one provider account a node may
/// use, with where it sends. This node shares the hub's `providers.toml`,
/// so a provider of its own already answers to the slug: it refuses the
/// definition, and the hub's page shows why.
#[test]
fn a_hub_shows_which_custom_provider_a_node_refused() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(REFUSAL_TEST, &[]);
        return;
    }
    let linked = managed(TestNode::local(Arc::default()).with_store());

    let added = add_provider(&linked.rig, DEFINED_URL);
    let again = add_provider(&linked.rig, DEFINED_URL);
    let unsafe_url = add_provider(&linked.rig, UNSAFE_URL);

    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!(unsafe_url.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = serde_json::from_str(&unsafe_url.body).unwrap();
    assert_eq!(body[KIND_FIELD], REFUSED_BASE_URL);
    let listed = fleet_provider_account(&linked.rig, DEFINED);
    assert_eq!(listed["kind"], KEYLESS_KIND);
    assert_eq!(listed[BASE_URL_FIELD], DEFINED_URL);
    let before = read(&linked.rig, &linked.id);
    let given = put(
        &linked.rig,
        &linked.id,
        Some(&etag(&before)),
        keyless_default(),
    );
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    eventually(NEVER_REFUSED, || {
        let body: Value = serde_json::from_str(&read(&linked.rig, &linked.id).body).unwrap();
        body[REFUSED_FIELD] == json!([{ "slug": DEFINED, "code": REFUSED_TAKEN }])
    });
    println!("{OWN_CONFIG_DONE}");
}

pub(super) fn keyless_default() -> Value {
    json!([{ "provider": DEFINED, "provider_account": KEYLESS_PROVIDER_ACCOUNT, "keyless": true }])
}

/// A key stored later under the name of a keyless provider's one provider account
/// never takes the keyless assignment's place: the hub lends it only once
/// the key's provider account is assigned itself.
#[test]
fn a_key_added_later_never_rides_on_a_keyless_assignment() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(KEYLESS_TEST, &[]);
        return;
    }
    let linked = managed(TestNode::local(Arc::default()));
    let added = add_provider(&linked.rig, DEFINED_URL);
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let before = read(&linked.rig, &linked.id);
    let given = put(
        &linked.rig,
        &linked.id,
        Some(&etag(&before)),
        keyless_default(),
    );
    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    store(&linked.rig, DEFINED, KEYLESS_PROVIDER_ACCOUNT, key(KEY));
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());

    let before_assigned = lend(
        &links,
        &linked.id,
        DEFINED,
        KEYLESS_PROVIDER_ACCOUNT,
        None,
        None,
    );
    let listed = read(&linked.rig, &linked.id);
    let keyed = put(
        &linked.rig,
        &linked.id,
        Some(&etag(&listed)),
        json!([{ "provider": DEFINED, "provider_account": KEYLESS_PROVIDER_ACCOUNT }]),
    );
    let after_assigned = lend(
        &links,
        &linked.id,
        DEFINED,
        KEYLESS_PROVIDER_ACCOUNT,
        None,
        None,
    );

    assert_eq!(
        before_assigned,
        LeaseOutcome::Refused {
            code: LEASE_NOT_ASSIGNED.to_owned()
        }
    );
    let listed: Value = serde_json::from_str(&listed.body).unwrap();
    let mut rows: Vec<(String, bool)> = listed[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .filter(|provider_account| provider_account["provider"] == DEFINED)
        .map(|provider_account| {
            (
                provider_account["kind"].as_str().unwrap().to_owned(),
                provider_account["assigned"] == true,
            )
        })
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            (API_KEY_KIND.to_owned(), false),
            (KEYLESS_KIND.to_owned(), true)
        ]
    );
    assert_eq!(keyed.status, StatusCode::OK, "{}", keyed.body);
    assert!(
        matches!(
            after_assigned,
            LeaseOutcome::Granted {
                grant: LeaseGrant::ApiKey { .. },
                ..
            }
        ),
        "{after_assigned:?}"
    );
    println!("{OWN_CONFIG_DONE}");
}

/// Two forms that add a provider under one name at once save it once:
/// the second finds the name taken. Under another name, both save.
#[test]
fn simultaneous_additions_of_one_provider_save_it_once() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(SIMULTANEOUS_TEST, &[]);
        return;
    }
    let rig = Rig::start();
    let add_named = |name: &str| {
        rig.send(
            Method::POST,
            HUB_PROVIDERS_PATH,
            Some(json!({ "name": name, "protocol": DEFINED_PROTOCOL, "base_url": DEFINED_URL })),
        )
        .status
    };

    let mut same = thread::scope(|scope| {
        let first = scope.spawn(|| add_named(DEFINED));
        let second = scope.spawn(|| add_named(DEFINED));
        [first.join().unwrap(), second.join().unwrap()]
    });
    let others = thread::scope(|scope| {
        let first = scope.spawn(|| add_named(FIRST_GATEWAY));
        let second = scope.spawn(|| add_named(SECOND_GATEWAY));
        [first.join().unwrap(), second.join().unwrap()]
    });

    same.sort();
    assert_eq!(same, [StatusCode::CREATED, StatusCode::CONFLICT]);
    assert_eq!(others, [StatusCode::CREATED, StatusCode::CREATED]);
    let file = ProvidersFile::load().unwrap();
    for slug in [DEFINED, FIRST_GATEWAY, SECOND_GATEWAY] {
        assert!(file.get(slug).is_some(), "{slug} was not saved");
    }
    println!("{OWN_CONFIG_DONE}");
}

fn provider_account_in<'a>(listed: &'a Value, provider: &str) -> &'a Value {
    listed[PROVIDER_ACCOUNTS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider_account| provider_account["provider"] == provider)
        .unwrap()
}

/// A custom provider written into the hub's `providers.toml` by hand,
/// whose definition reads a variable in its base URL, default model, or
/// purposes, or carries a secret in its base URL, is listed as not lendable
/// with why, and its definition reaches no answer, log line, or message to
/// a node, even once assigned behind the list's back. The form refuses a
/// reference before it saves anything.
#[test]
fn a_custom_provider_whose_definition_holds_a_secret_never_leaves_the_hub() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(EXPORT_TEST, &[(CANARY_ENV, CANARY)]);
        return;
    }
    let logs = capture_logs();
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let added = add_provider(&linked.rig, DEFINED_URL);
    assert_eq!(added.status, StatusCode::CREATED, "{}", added.body);
    let referenced = add_provider(&linked.rig, REFERENCED_URL);
    assert_eq!(referenced.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = serde_json::from_str(&referenced.body).unwrap();
    assert_eq!(body[KIND_FIELD], REFERENCE_KIND);
    let file = config_dir_path().unwrap().join(PROVIDERS_FILE);
    let mut written = fs::read_to_string(&file).unwrap();
    for (slug, table) in SECRET_DEFINITIONS {
        written.push_str(&format!(
            "\n[{slug}]\nprotocol = \"{DEFINED_PROTOCOL}\"\n{table}\n"
        ));
        store(&linked.rig, slug, WORK, key(KEY));
    }
    fs::write(&file, written).unwrap();
    let assigned: Vec<Assignment> = SECRET_DEFINITIONS
        .iter()
        .map(|(slug, _)| Assignment {
            provider: (*slug).to_owned(),
            provider_account: work_name(),
            keyless: false,
        })
        .collect();
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let tenure = managed_in(&links, &linked.id).unwrap();
    let before = read(&linked.rig, &linked.id);
    let revision: u64 = etag(&before).trim_matches('"').parse().unwrap();

    let refused = put(
        &linked.rig,
        &linked.id,
        Some(&etag(&before)),
        serde_json::to_value(&assigned).unwrap(),
    );
    links
        .hub_provider_accounts
        .replace(&linked.id, revision, tenure.as_ref(), assigned)
        .unwrap()
        .unwrap();
    let Ok(lending) = lent_to(&links, &linked.id) else {
        panic!("the hub could not say what it lends");
    };

    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body: Value = serde_json::from_str(&refused.body).unwrap();
    assert_eq!(body[KIND_FIELD], NOT_LEASABLE_KIND);
    assert!(lending.provider_accounts.is_empty() && lending.providers.is_empty());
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
    let node_page = read(&linked.rig, &linked.id).body;
    let fleet_page = linked.rig.send(Method::GET, FLEET_PATH, None).body;
    for page in [&node_page, &fleet_page] {
        let listed: Value = serde_json::from_str(page).unwrap();
        for (slug, reason) in SECRET_REASONS {
            let provider_account = provider_account_in(&listed, slug);
            assert_eq!(
                provider_account[LEASABLE_FIELD], false,
                "{provider_account}"
            );
            assert_eq!(
                provider_account[UNLENDABLE_FIELD], reason,
                "{provider_account}"
            );
            assert!(
                provider_account.get(BASE_URL_FIELD).is_none(),
                "{provider_account}"
            );
        }
        assert_eq!(
            provider_account_in(&listed, DEFINED)[BASE_URL_FIELD],
            DEFINED_URL
        );
    }
    let said = [
        node_page,
        fleet_page,
        String::from_utf8_lossy(&told).into_owned(),
        logs.text(),
    ];
    for text in said {
        for secret in [CANARY, USER_CANARY, QUERY_CANARY, CANARY_ENV] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
    }
    println!("{OWN_CONFIG_DONE}");
}

/// The hub lends its custom provider's whole definition, model facts
/// included, and tells the node again once the provider's form changes one.
/// This node shares the hub's `providers.toml`, so its own table takes the
/// slug: it refuses each definition it is told, and logs that it did.
#[test]
fn a_hub_lends_its_providers_whole_definition_again_once_edited() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(FACTS_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    let mut file = ProvidersFile::load().unwrap();
    let written = ProviderDef {
        api_key: None,
        ..ninfer()
    };
    file.upsert(NINFER.to_owned(), written).unwrap();
    file.save().unwrap();
    let linked = managed(TestNode::local(Arc::default()).with_store());
    store(&linked.rig, NINFER, WORK, key(KEY));
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let lent = || match lent_to(&links, &linked.id) {
        Ok(lending) => lending.providers,
        Err(_) => panic!("the hub could not say what it lends"),
    };
    let told_times = || logs.text().matches(NODE_REFUSED_LINE).count();
    let before = read(&linked.rig, &linked.id);
    let given = put(
        &linked.rig,
        &linked.id,
        Some(&etag(&before)),
        json!([{ "provider": NINFER, "provider_account": WORK }]),
    );
    eventually(NEVER_TOLD, || told_times() > 0);
    let first = lent();
    let listed: Value = serde_json::from_str(
        &linked
            .rig
            .send(Method::GET, &self_path(PROVIDERS_PATH), None)
            .body,
    )
    .unwrap();
    let mut form = provider_entry(&listed, NINFER)[DEFINITION_FIELD].clone();
    form[MODEL_DEFAULTS_FIELD][MAX_OUTPUT_FIELD] = json!(CHANGED_OUTPUT);
    let told_before = told_times();

    let edited = linked.rig.hub.send(
        Method::PUT,
        &self_path(&PROVIDER_PATH.replace(SLUG_PLACEHOLDER, NINFER)),
        |request| {
            request
                .bearer_auth(&linked.rig.token)
                .header(
                    IF_MATCH,
                    format!("\"{}\"", listed[REVISION_FIELD].as_str().unwrap()),
                )
                .json(&form)
        },
    );

    assert_eq!(given.status, StatusCode::OK, "{}", given.body);
    let origin = first[0].origin.clone();
    assert!(origin.is_some());
    assert_eq!(
        first,
        [HubProvider {
            origin: origin.clone(),
            ..told(&ninfer()).unwrap()
        }]
    );
    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    eventually(NEVER_RETOLD, || told_times() > told_before);
    let again = lent();
    assert_eq!(again[0].origin, origin);
    let defaults = again[0].model_defaults.as_ref().unwrap();
    assert_eq!(defaults.max_output_tokens, Some(CHANGED_OUTPUT));
    assert_eq!(defaults.context_window, Some(NINFER_WINDOW));
    println!("{OWN_CONFIG_DONE}");
}

/// The entry `slug` of a `GET /manage/providers` answer.
fn provider_entry<'a>(listed: &'a Value, slug: &str) -> &'a Value {
    listed[PROVIDERS_FIELD]
        .as_array()
        .unwrap()
        .iter()
        .find(|provider| provider["slug"] == slug)
        .unwrap()
}

/// A provider account the hub keeps out of its own sessions is still lent: the
/// node leases it, and the hub's page says it is lend only.
#[test]
fn a_lend_only_provider_account_is_still_lent_to_its_node() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(LEND_ONLY_TEST, &[]);
        return;
    }
    let mut file = ProvidersFile::load().unwrap();
    let entry = ProviderAccountDef {
        name: WORK.to_owned(),
        api_key: None,
        fallback: false,
        lend_only: true,
    };
    file.upsert_provider_account(SUBSCRIPTION_PROVIDER, &entry)
        .unwrap();
    file.save().unwrap();

    let linked = leased();

    let listed = fleet_provider_account(&linked.rig, SUBSCRIPTION_PROVIDER);
    assert_eq!(
        (&listed[LEND_ONLY_FIELD], &listed["nodes"]),
        (&json!(true), &json!([linked.id]))
    );
    println!("{OWN_CONFIG_DONE}");
}
