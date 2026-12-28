//! The hub's remote MCP servers lent to the nodes it manages: which of them
//! may leave the hub, assigning them in bulk, the node refusing one under a
//! name of its own, and a session on the node running a lent server's tools
//! until the hub takes it off.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;

use caudra_agent::mcp::call::CallScope;
use caudra_agent::mcp::config::{McpConfigErrors, McpConfigSource, McpServerStatus};
use caudra_agent::mcp::error::McpError;
use caudra_agent::mcp::{McpHandle, McpServerSet, McpToolBinding, start_with_extra};
use caudra_config::PROJECT_DIR;
use caudra_config::config_version::CONFIG_VERSION_KEY;
use caudra_config::global_config_dir;
use caudra_config::mcp::{MCP_FILE, MCP_VERSION};
use caudra_config::providers::PROVIDERS_FILE;
use caudra_config::spaces::SpaceContext;
use caudra_link::control::{
    LeaseGrant, LeaseOutcome, MAX_CONTROL_MESSAGE, REFUSED_NAME_TAKEN, REFUSED_STALE_DEFINITION,
};
use caudra_providers::provider_accounts::hub::{
    HubLeases, LentMcpRefusal, install_hub_leases, lent_mcp, lent_mcp_credential,
};
use caudra_storage::auth::{
    McpAuthData, McpServerName, OAuthTokens, delete_mcp_auth, load_mcp_auth, now_millis,
    save_mcp_auth,
};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::OpenSession;
use flume::{Receiver, Sender};
use futures_lite::future;
use futures_util::future::BoxFuture;
use http::header::CONTENT_LENGTH;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::runtime::Runtime;
use tokio::time;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::hub_assignments::{
    ASSIGNED, REFUSED, REMOVED, assignments, body, change_now, hold, holding, nodes, outcome,
    outcomes,
};
use super::hub_provider_accounts::{leases, managed};
use super::{Linked, TestNode, WAIT, eventually};
use crate::link::LinkHub;
use crate::link::headless::reread_lent_mcp;
use crate::link::hub_mcp::{
    HEADER_UNRESOLVED_KIND, HEADER_VALUES_KIND, HUB_MCP_FILE, SIGNS_IN_TWICE_KIND, STDIO_KIND,
    UNKNOWN_MCP_KIND, URL_UNRESOLVED_KIND, lend,
};
use crate::link::hub_provider_accounts::{
    LEASE_SIGNED_OUT, LEASE_TOO_LARGE, Pause, lent_to, tenures,
};
use crate::test_logs::capture_logs;
use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, Reply, in_own_config};
use crate::{AcpConnector, AcpInput, AcpOutput, AcpStopError, HostClaim, HostSessions, IdleClose};

const HUB_MCP_PATH: &str = "/api/hub-mcp";
const LISTING_TEST: &str = "link::tests::hub_mcp::a_hub_lends_a_keyless_or_header_remote_server_and_its_node_refuses_its_own_name";
const HEADERS_TEST: &str =
    "link::tests::hub_mcp::a_session_signs_in_to_a_lent_server_with_the_hubs_headers";
const RENEWAL_TEST: &str =
    "link::tests::hub_mcp::a_session_renews_the_hubs_token_once_the_server_turns_it_away";
const REFUSED_RENEWAL_TEST: &str = "link::tests::hub_mcp::a_renewal_the_server_refuses_shows_the_server_signed_out_and_is_never_asked_again";
const TWICE: &str = "twice";
const CLIENT_ID: &str = "caudra-test";
const AUTHORIZATION: &str = "Authorization";
const EXTRA_HEADER: &str = "X-Tenant";
const ACCESS_SECRET: &str = "access-canary-mcp-token";
const RENEWED_SECRET: &str = "renewed-canary-mcp-token";
const REFRESH_SECRET: &str = "refresh-canary-mcp-token";
const TOKEN_PATH: &str = "/token";
const INVALID_GRANT: &str = "invalid_grant";
const BEARER: &str = "Bearer ";
const SIGNED_IN: &str = "signed_in";
const SIGN_IN_REFUSED: &str = "refused";
const NEVER_SIGNED_OUT: &str = "the session never showed the hub signed out of the server";
const TOKEN_LIFETIME_MS: u64 = 3_600_000;
const LEND_SEPARATOR: char = '/';
const SESSION_TEST: &str =
    "link::tests::hub_mcp::a_session_runs_a_lent_servers_tools_until_the_hub_takes_it_off";
const UNREADABLE_TEST: &str = "link::tests::hub_mcp::a_hub_mcp_file_that_does_not_load_lends_the_node_no_server_and_fails_nothing_else";
const BARRIER_TEST: &str = "link::tests::hub_mcp::an_mcp_assignment_checked_before_a_removal_is_gone_once_the_node_pairs_again";
const OPEN: &str = "manuals";
const KEYED: &str = "keyed";
const LOCAL: &str = "local";
const REFERENCED: &str = "referenced";
const MISSING: &str = "missing";
const OPEN_URL: &str = "https://manuals.example.com/mcp";
/// What turns a server off for the hub's own sessions in its `mcp.toml`.
const OFF_ON_HUB: &str = "enabled = false\n";
const HEADER_SECRET: &str = "Bearer sk-canary-mcp-header";
const NOT_LEASABLE: &str = "not_leasable";
const MCP_LINE: &str = "changed which hub MCP servers a node may use";
const TOOL: &str = "lookup";
const ENDPOINT_PATH: &str = "/mcp";
const DISCOVER: &str = "server/discover";
const INITIALIZE: &str = "initialize";
const TOOLS_LIST: &str = "tools/list";
const TOOLS_CALL: &str = "tools/call";
const UNASSIGNED: &str = "unassigned";
const DISCONNECTED: &str = "disconnected";
const LOCAL_FILE_BROKEN: &str = "local_file_broken";
const REMOVAL: &str = "removal";
const BROKEN_TOML: &str = "this is not valid toml {{";
const LEGACY_VERSION: &str = "2025-03-26";
const METHOD_NOT_FOUND: i64 = -32601;
const NEVER_REFUSED: &str = "the hub never heard the node refuse its server";
const NEVER_LENT: &str = "the node never took the hub's server";
const NEVER_RAN: &str = "the session never ran the lent server's tools";
const NEVER_DROPPED: &str = "the session kept the server the hub took off";
const NEVER_GRANTED: &str = "the hub never lent its sign-in for the definition it holds";
const NEVER_RENEWING: &str = "the hub never began to renew its sign-in";
const SHOWN_SECRET: &str = "a lent secret reached";
const LOGS: &str = "the logs";
const HUB_REPLY: &str = "a reply of the hub";
const SESSION_ERRORS: &str = "the session's errors";
const SESSION_STATUS: &str = "the session's server status";
const MOVED_PATH: &str = "/moved";
const DOTENV: &str = ".env";
const KEY_VARIABLE: &str = "CAUDRA_TEST_HUB_MCP_KEY";
const KEY_FILE: &str = "mcp-key";
const ENV_REFERENCE: &str = "env";
const FILE_REFERENCE: &str = "file";
const FIRST_KEY: &str = "sk-canary-first-resolved";
const SECOND_KEY: &str = "sk-canary-second-resolved";
const UNSENT_LINE: &str = "a header has no value the hub can send";
const DEFINITION: &str = "the definition a node gets";
const REFUSAL: &str = "the lease's refusal";
const LINE_BREAK: &str = "first\nsecond";
const FILLER: &str = "a";
const URL_VARIABLE: &str = "CAUDRA_TEST_HUB_MCP_URL";
const URL_REFERENCE: &str = "{env:CAUDRA_TEST_HUB_MCP_URL}";
const FIRST_HIDDEN_URL: &str = "https://first-hidden-canary.example.com/mcp";
const SECOND_HIDDEN_URL: &str = "https://second-hidden-canary.example.com/mcp";
const HIDDEN_HOST: &str = "hidden-canary";
const SHOWN_URL: &str = "a hidden URL reached";
/// The path of the URL the hub hides, apart from its host.
const HIDDEN_PATH: &str = "/hidden-path-canary";
/// One byte past the most a `{file:PATH}` reference reads.
const OVER_FILE_LIMIT: usize = (1 << 20) + 1;

fn mcp(name: &str, keyless: bool) -> Value {
    json!({ "kind": "mcp", "name": name, "keyless": keyless })
}

fn write_mcp(path: &Path, servers: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        path,
        format!("{CONFIG_VERSION_KEY} = {MCP_VERSION}\n{servers}"),
    )
    .unwrap();
}

/// One server of `GET /api/hub-mcp`, by name.
fn listed(page: &Value, name: &str) -> Value {
    page["servers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|server| server["name"] == name)
        .cloned()
        .unwrap()
}

/// The hub's global `mcp.toml` holds a keyless remote server, one that
/// sends a header, a stdio one, one whose URL reads a variable, and one
/// that sends a header and signs in with OAuth too. Only the first two may leave the hub, the one with a header
/// only as signing in, its list names the header and never shows its
/// value, and the node, which shares that file in this process, refuses
/// each lent server under its own server's name.
#[test]
fn a_hub_lends_a_keyless_or_header_remote_server_and_its_node_refuses_its_own_name() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(LISTING_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    write_mcp(
        &global_config_dir().unwrap().join(MCP_FILE),
        &format!(
            "[mcp.{OPEN}]\nurl = \"{OPEN_URL}\"\n\
             [mcp.{KEYED}]\nurl = \"{OPEN_URL}\"\nheaders = {{ {AUTHORIZATION} = \"{HEADER_SECRET}\" }}\n\
             [mcp.{LOCAL}]\ncommand = [\"manuals-server\"]\n\
             [mcp.{REFERENCED}]\nurl = \"{{env:MCP_URL}}\"\n\
             [mcp.{TWICE}]\nurl = \"{OPEN_URL}\"\nheaders = {{ {AUTHORIZATION} = \"{HEADER_SECRET}\" }}\noauth = {{ client_id = \"{CLIENT_ID}\" }}\n"
        ),
    );
    let linked = managed(TestNode::local(Arc::default()).with_store());

    let given = change_now(
        &linked.rig,
        json!([
            { "resource": mcp(OPEN, true), "add": nodes(&[&linked.id]) },
            { "resource": mcp(KEYED, false), "add": nodes(&[&linked.id]) },
            { "resource": mcp(LOCAL, true), "add": nodes(&[&linked.id]) },
            { "resource": mcp(REFERENCED, true), "add": nodes(&[&linked.id]) },
            { "resource": mcp(TWICE, false), "add": nodes(&[&linked.id]) },
            { "resource": mcp(MISSING, true), "add": nodes(&[&linked.id]) },
        ]),
    );

    assert_eq!(
        outcomes(&given),
        [
            outcome(&linked.id, ASSIGNED, None),
            outcome(&linked.id, ASSIGNED, None),
            outcome(&linked.id, REFUSED, Some(NOT_LEASABLE)),
            outcome(&linked.id, REFUSED, Some(NOT_LEASABLE)),
            outcome(&linked.id, REFUSED, Some(NOT_LEASABLE)),
            outcome(&linked.id, REFUSED, Some(UNKNOWN_MCP_KIND)),
        ]
    );
    let answered = body(&given);
    let reasons: Vec<&Value> = answered["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|result| &result["reason"])
        .collect();
    assert_eq!(
        reasons[2..5],
        [
            &json!(STDIO_KIND),
            &json!(URL_UNRESOLVED_KIND),
            &json!(SIGNS_IN_TWICE_KIND),
        ]
    );
    let held = holding(&given, &linked.id)["mcp"].clone();
    assert_eq!(held[0]["name"], KEYED);
    assert_eq!(held[0].get("keyless"), None);
    assert_eq!(held[1]["name"], OPEN);
    assert_eq!(held[1]["keyless"], true);
    assert_eq!(held[1]["by"]["kind"], "device");
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let lent: Vec<(String, Vec<String>)> = lent_to(&links, &linked.id)
        .ok()
        .unwrap()
        .mcp
        .into_iter()
        .map(|server| (server.name, server.headers))
        .collect();
    assert_eq!(
        lent,
        [
            (KEYED.to_owned(), vec![AUTHORIZATION.to_owned()]),
            (OPEN.to_owned(), Vec::new())
        ]
    );
    eventually(NEVER_REFUSED, || {
        holding(&assignments(&linked.rig), &linked.id)["refused_mcp"]
            == json!([
                { "name": KEYED, "code": REFUSED_NAME_TAKEN },
                { "name": OPEN, "code": REFUSED_NAME_TAKEN },
            ])
    });

    let page = linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    let open = listed(&listing, OPEN);
    assert_eq!(open["lendable"], true);
    assert_eq!(open["url"], OPEN_URL);
    assert_eq!(open["nodes"], json!([linked.id]));
    let keyed = listed(&listing, KEYED);
    assert_eq!(keyed["lendable"], true, "{keyed}");
    assert_eq!(keyed["auth"], "headers", "{keyed}");
    assert_eq!(keyed["headers"], json!([AUTHORIZATION]), "{keyed}");
    assert_eq!(keyed.get("sign_in"), None, "{keyed}");
    assert_eq!(keyed["nodes"], json!([linked.id]), "{keyed}");
    assert_eq!(keyed["shared_identity"], false, "{keyed}");
    for (name, unlendable) in [
        (LOCAL, STDIO_KIND),
        (REFERENCED, URL_UNRESOLVED_KIND),
        (TWICE, SIGNS_IN_TWICE_KIND),
    ] {
        let server = listed(&listing, name);
        assert_eq!(server["lendable"], false, "{server}");
        assert_eq!(server["unlendable"], unlendable, "{server}");
        assert_eq!(server["nodes"], json!([]), "{server}");
    }

    let taken = change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, true), "remove": nodes(&[&linked.id]) }]),
    );

    assert_eq!(outcomes(&taken), [outcome(&linked.id, REMOVED, None)]);
    let still: Vec<String> = lent_to(&links, &linked.id)
        .ok()
        .unwrap()
        .mcp
        .into_iter()
        .map(|server| server.name)
        .collect();
    assert_eq!(still, [KEYED]);
    let text = logs.text();
    let audited: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(MCP_LINE))
        .collect();
    assert_eq!(audited.len(), 3, "{text}");
    assert!(
        audited
            .iter()
            .all(|line| line.contains(OPEN) || line.contains(KEYED)),
        "{text}"
    );
    for (surface, shown) in [
        (LOGS, &text),
        (HUB_REPLY, &given.body),
        (HUB_REPLY, &taken.body),
        (HUB_REPLY, &page.body),
    ] {
        assert!(!shown.contains(HEADER_SECRET), "{SHOWN_SECRET}: {surface}");
    }
    println!("{OWN_CONFIG_DONE}");
}

/// A hub whose `mcp.toml` no longer loads lends the node no MCP server,
/// and what else it lends the node still reaches it.
#[test]
fn a_hub_mcp_file_that_does_not_load_lends_the_node_no_server_and_fails_nothing_else() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(UNREADABLE_TEST, &[]);
        return;
    }
    let file = global_config_dir().unwrap().join(MCP_FILE);
    write_mcp(&file, &format!("[mcp.{OPEN}]\nurl = \"{OPEN_URL}\"\n"));
    let linked = managed(TestNode::local(Arc::default()));
    change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, true), "add": nodes(&[&linked.id]) }]),
    );
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());

    fs::write(&file, BROKEN_TOML).unwrap();

    let lending = lent_to(&links, &linked.id);
    assert!(lending.is_ok_and(|lending| lending.mcp.is_empty()));
    println!("{OWN_CONFIG_DONE}");
}

/// Where `reference` reads the key beside the hub's `mcp.toml` at `hub_file`:
/// the `.env` beside it or a file of its own, holding `key`, or removed.
fn place_key(hub_file: &Path, reference: &str, key: Option<&str>) {
    let (path, text) = match reference {
        ENV_REFERENCE => (
            hub_file.with_file_name(DOTENV),
            key.map(|key| format!("{KEY_VARIABLE}={key}\n")),
        ),
        _ => (hub_file.with_file_name(KEY_FILE), key.map(str::to_owned)),
    };
    match text {
        Some(text) => fs::write(path, text).unwrap(),
        None => fs::remove_file(path).unwrap(),
    }
}

/// The hub assigns `OPEN`, which sends an `Authorization` header `written`
/// as `mcp.toml` writes it, to a node it manages, and answers the digest
/// of the definition it lends and what assigning it answered.
fn lending_header(hub_file: &Path, written: &str) -> (Linked, Arc<LinkHub>, String, Reply) {
    write_mcp(
        hub_file,
        &format!(
            "[mcp.{OPEN}]\nurl = \"{OPEN_URL}\"\nheaders = {{ {AUTHORIZATION} = \"{written}\" }}\n"
        ),
    );
    HUB_MCP_FILE.set(hub_file.to_path_buf()).unwrap();
    let linked = managed(TestNode::local(Arc::default()));
    let given = change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, false), "add": nodes(&[&linked.id]) }]),
    );
    assert_eq!(outcomes(&given), [outcome(&linked.id, ASSIGNED, None)]);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let digest = lent_digest(&links, &linked.id);
    (linked, links, digest, given)
}

/// The value of the `Authorization` header a lease grants.
fn sent(outcome: &LeaseOutcome) -> String {
    let LeaseOutcome::Granted {
        grant: LeaseGrant::Headers { headers },
        ..
    } = outcome
    else {
        panic!("{outcome:?}");
    };
    headers[AUTHORIZATION].expose().to_owned()
}

/// A header value that reads a variable or a file is lent with what it
/// reads on the hub at each lease, so changing the variable or the file
/// reaches the next lease under the same definition. Once it reads
/// nothing, the hub refuses the lease, its list names the header, and its
/// log names the header. No value it read reaches a log, an audit line, a
/// reply, the definition, or the refusal.
#[test_case(ENV_REFERENCE ; "env")]
#[test_case(FILE_REFERENCE ; "file")]
fn a_header_reference_lends_what_it_reads_on_the_hub_at_each_lease(reference: &str) {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let logs = capture_logs();
    let hub_config = TempDir::new().unwrap();
    let hub_file = hub_config.path().join(MCP_FILE);
    let written = match reference {
        ENV_REFERENCE => format!("{BEARER}{{env:{KEY_VARIABLE}}}"),
        _ => format!("{BEARER}{{file:{KEY_FILE}}}"),
    };
    place_key(&hub_file, reference, Some(FIRST_KEY));
    let (linked, links, digest, given) = lending_header(&hub_file, &written);

    let first = lend(&links, &linked.id, OPEN, None, Some(&digest));
    place_key(&hub_file, reference, Some(SECOND_KEY));
    let second = lend(&links, &linked.id, OPEN, None, Some(&digest));
    let digest_after = lent_digest(&links, &linked.id);
    place_key(&hub_file, reference, None);
    let unresolved = lend(&links, &linked.id, OPEN, None, Some(&digest));
    let page = linked.rig.send(Method::GET, HUB_MCP_PATH, None);

    assert_eq!(
        [sent(&first), sent(&second)],
        [
            format!("{BEARER}{FIRST_KEY}"),
            format!("{BEARER}{SECOND_KEY}")
        ]
    );
    assert_eq!(digest_after, digest);
    assert_eq!(unresolved, refused(HEADER_UNRESOLVED_KIND));
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    let server = listed(&listing, OPEN);
    assert_eq!(server["lendable"], true, "{server}");
    assert_eq!(server["unresolved"], json!([AUTHORIZATION]), "{server}");
    let text = logs.text();
    assert!(
        text.lines()
            .any(|line| line.contains(UNSENT_LINE) && line.contains(AUTHORIZATION)),
        "{text}"
    );
    let definition = serde_json::to_string(&lent_to(&links, &linked.id).ok().unwrap().mcp).unwrap();
    let refusal = format!("{unresolved:?}");
    for key in [FIRST_KEY, SECOND_KEY] {
        for (surface, shown) in [
            (LOGS, &text),
            (HUB_REPLY, &given.body),
            (HUB_REPLY, &page.body),
            (DEFINITION, &definition),
            (REFUSAL, &refusal),
        ] {
            assert!(!shown.contains(key), "{SHOWN_SECRET}: {surface}");
        }
    }
    println!("{OWN_CONFIG_DONE}");
}

/// A header value read from a file is held to what a written one is: one
/// HTTP carries and that fits one link message, and a file larger than a
/// reference reads lends nothing.
#[test_case(LINE_BREAK, 1, HEADER_VALUES_KIND ; "a_line_break")]
#[test_case(FILLER, 2 * MAX_CONTROL_MESSAGE, LEASE_TOO_LARGE ; "too_long_for_a_link_message")]
#[test_case(FILLER, OVER_FILE_LIMIT, HEADER_UNRESOLVED_KIND ; "a_file_over_the_limit")]
fn a_header_file_the_hub_cannot_send_lends_nothing(contents: &str, times: usize, code: &str) {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let hub_config = TempDir::new().unwrap();
    let hub_file = hub_config.path().join(MCP_FILE);
    place_key(&hub_file, FILE_REFERENCE, Some(&contents.repeat(times)));
    let (linked, links, digest, _) = lending_header(&hub_file, &format!("{{file:{KEY_FILE}}}"));

    let leased = lend(&links, &linked.id, OPEN, None, Some(&digest));

    assert_eq!(leased, refused(code));
    println!("{OWN_CONFIG_DONE}");
}

/// A server the hub's `mcp.toml` turns off stays lent to the node it is
/// assigned to, as `enabled` is only the hub's own use of it: the hub's
/// list shows it lendable to that node, and the hub's own sessions leave it
/// off.
#[test]
fn a_server_the_hub_turns_off_for_itself_stays_lent_to_its_node() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    write_mcp(
        &global_config_dir().unwrap().join(MCP_FILE),
        &format!("[mcp.{OPEN}]\nurl = \"{OPEN_URL}\"\n{OFF_ON_HUB}"),
    );
    let linked = managed(TestNode::local(Arc::default()));
    let project = TempDir::new().unwrap();

    let given = change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, true), "add": nodes(&[&linked.id]) }]),
    );
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let lent: Vec<String> = lent_to(&links, &linked.id)
        .ok()
        .unwrap()
        .mcp
        .into_iter()
        .map(|server| server.name)
        .collect();
    let page = linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    let space = SpaceContext::detached();
    let (own, _) = future::block_on(start_with_extra(project.path(), Vec::new(), &space));

    assert_eq!(outcomes(&given), [outcome(&linked.id, ASSIGNED, None)]);
    assert_eq!(lent, [OPEN]);
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    let listed = listed(&listing, OPEN);
    assert_eq!(listed["lendable"], true, "{listed}");
    assert_eq!(listed.get("unlendable"), None, "{listed}");
    assert_eq!(listed["nodes"], json!([linked.id]), "{listed}");
    let status = own
        .reader()
        .load()
        .infos
        .iter()
        .find(|info| info.name == OPEN)
        .map(|info| info.status.clone());
    assert_eq!(status, Some(McpServerStatus::Disabled));
    println!("{OWN_CONFIG_DONE}");
}

/// Writes `url` to [`URL_VARIABLE`] in the `.env` beside the hub's
/// `mcp.toml` at `hub_file`, or removes it.
fn place_url(hub_file: &Path, url: Option<&str>) {
    let dotenv = hub_file.with_file_name(DOTENV);
    match url {
        Some(url) => {
            fs::create_dir_all(hub_file.parent().unwrap()).unwrap();
            fs::write(dotenv, format!("{URL_VARIABLE}={url}\n")).unwrap();
        }
        None => fs::remove_file(dotenv).unwrap(),
    }
}

/// A URL that reads a variable is lent as the hub reads it now, marked
/// hidden, under a digest that moves with what it reads and never holds it.
/// The hub's list shows the URL as written, and once the variable reads
/// nothing the server stays on the hub with `url_unresolved`. No URL it read
/// reaches a log, an audit line, or a reply.
#[test]
fn a_url_reference_lends_what_it_reads_on_the_hub_and_hides_it() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let logs = capture_logs();
    let hub_config = TempDir::new().unwrap();
    let hub_file = hub_config.path().join(MCP_FILE);
    place_url(&hub_file, Some(FIRST_HIDDEN_URL));
    write_mcp(
        &hub_file,
        &format!("[mcp.{OPEN}]\nurl = \"{URL_REFERENCE}\"\n"),
    );
    HUB_MCP_FILE.set(hub_file.clone()).unwrap();
    let linked = managed(TestNode::local(Arc::default()));
    let given = change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, true), "add": nodes(&[&linked.id]) }]),
    );
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let lent_now = || lent_to(&links, &linked.id).ok().unwrap().mcp;

    let first = lent_now().remove(0);
    place_url(&hub_file, Some(SECOND_HIDDEN_URL));
    let second = lent_now().remove(0);
    let page = linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    place_url(&hub_file, None);
    let gone = lent_now();
    let unresolved_page = linked.rig.send(Method::GET, HUB_MCP_PATH, None);

    assert_eq!(outcomes(&given), [outcome(&linked.id, ASSIGNED, None)]);
    assert_eq!(
        [first.url.as_str(), second.url.as_str()],
        [FIRST_HIDDEN_URL, SECOND_HIDDEN_URL]
    );
    assert!(first.url_hidden && second.url_hidden);
    assert_ne!(first.url_mark, second.url_mark);
    assert_ne!(first.digest(), second.digest());
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    let listed_now = listed(&listing, OPEN);
    assert_eq!(listed_now["lendable"], true, "{listed_now}");
    assert_eq!(listed_now["url"], URL_REFERENCE, "{listed_now}");
    assert!(gone.is_empty());
    let listing: Value = serde_json::from_str(&unresolved_page.body).unwrap();
    let unresolved = listed(&listing, OPEN);
    assert_eq!(
        unresolved["unlendable"], URL_UNRESOLVED_KIND,
        "{unresolved}"
    );
    assert_eq!(unresolved["nodes"], json!([linked.id]), "{unresolved}");
    let marks = format!(
        "{} {} {:?} {:?}",
        first.digest(),
        second.digest(),
        first.url_mark,
        second.url_mark
    );
    let text = logs.text();
    for (surface, shown) in [
        (LOGS, &text),
        (HUB_REPLY, &given.body),
        (HUB_REPLY, &page.body),
        (HUB_REPLY, &unresolved_page.body),
        (DEFINITION, &marks),
    ] {
        assert!(!shown.contains(HIDDEN_HOST), "{SHOWN_URL}: {surface}");
    }
    println!("{OWN_CONFIG_DONE}");
}

/// A session on the node runs the tools of a server at a URL the hub
/// hides, and the node never shows it: the session's status, errors and
/// logs, the hub's list, and the node's files hold no trace of where it
/// sends.
#[test]
fn a_session_reaches_a_url_the_hub_hides_and_never_shows_it() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let logs = capture_logs();
    let project = TempDir::new().unwrap();
    let lent = LentSession::lending(project.path(), Lending::HiddenUrl);

    let called = future::block_on(lent.lookup().call(&json!({}), &CallScope::none()));

    assert!(called.is_ok(), "{called:?}");
    assert_eq!(lent.calls.try_iter().count(), 1);
    let snapshot = lent.session.reader().load();
    let info = snapshot
        .infos
        .iter()
        .find(|info| info.name == OPEN)
        .unwrap();
    assert_eq!(info.url, None);
    assert!(info.resolved_addresses.is_empty());
    let page = lent.linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    assert_eq!(listed(&listing, OPEN)["url"], URL_REFERENCE);
    let authority = lent
        .url
        .split_once("://")
        .and_then(|(_, rest)| rest.strip_suffix(HIDDEN_PATH))
        .unwrap();
    let text = logs.text();
    let (errors, status) = (lent.errors.to_string(), format!("{info:?}"));
    for canary in [authority, HIDDEN_PATH] {
        for (surface, shown) in [
            (LOGS, &text),
            (HUB_REPLY, &page.body),
            (SESSION_ERRORS, &errors),
            (SESSION_STATUS, &status),
        ] {
            assert!(!shown.contains(canary), "{SHOWN_URL}: {surface}");
        }
        assert_eq!(
            files_holding(lent.linked.node.root(), canary),
            Vec::<PathBuf>::new()
        );
    }
    println!("{OWN_CONFIG_DONE}");
}

/// A server the hub removes leaves the node at once, even while the hub's
/// `providers.toml` does not load, and a call bound to it before never
/// reaches it.
#[test]
fn a_server_the_hub_removes_withdraws_a_bound_call_while_its_providers_do_not_load() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let project = TempDir::new().unwrap();
    let lent = LentSession::start(project.path());
    let bound = lent.lookup();
    fs::write(
        global_config_dir().unwrap().join(PROVIDERS_FILE),
        BROKEN_TOML,
    )
    .unwrap();

    write_mcp(HUB_MCP_FILE.get().unwrap(), "");
    let links = lent.linked.rig.hub.server.links().unwrap();
    links.hub_provider_accounts().lending_changed();
    lent.until(NEVER_DROPPED, |source| source.is_none());

    let called = future::block_on(bound.call(&json!({}), &CallScope::none()));
    assert!(
        matches!(called, Err(McpError::Withdrawn { .. })),
        "{called:?}"
    );
    assert_eq!(lent.calls.try_iter().count(), 0);
    println!("{OWN_CONFIG_DONE}");
}

/// A session started on the node runs the tools of the server the hub
/// lends, which takes the place of a project server by its name, and drops
/// them once the hub takes the server off the node, which brings the
/// project's server back.
#[test]
fn a_session_runs_a_lent_servers_tools_until_the_hub_takes_it_off() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(SESSION_TEST, &[]);
        return;
    }
    let project = TempDir::new().unwrap();
    write_mcp(
        &project.path().join(PROJECT_DIR).join(MCP_FILE),
        &format!("[mcp.{OPEN}]\ncommand = [\"project-manuals\"]\n"),
    );
    let lent = LentSession::start(project.path());

    assert!(lent.errors.to_string().contains(OPEN), "{}", lent.errors);
    let called = future::block_on(lent.lookup().call(&json!({}), &CallScope::none()));
    assert!(called.is_ok(), "{called:?}");
    assert_eq!(lent.calls.try_iter().count(), 1);
    lent.unassign();
    lent.until(NEVER_DROPPED, |source| {
        source == Some(McpConfigSource::Project)
    });
    println!("{OWN_CONFIG_DONE}");
}

/// A session on the node signs in to the server the hub lends with the
/// hub's header, which reaches the server and never a log, a reply, an
/// error, or a file of the node's. A grant goes only with the definition
/// the node holds: once the hub sends another header too, it refuses to
/// lend for the definition before and lends both for the new one.
#[test]
fn a_session_signs_in_to_a_lent_server_with_the_hubs_headers() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(HEADERS_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    let project = TempDir::new().unwrap();
    let lent = LentSession::lending(project.path(), Lending::Headers);

    let called = future::block_on(lent.lookup().call(&json!({}), &CallScope::none()));

    assert!(called.is_ok(), "{called:?}");
    assert_eq!(lent.calls.try_iter().count(), 1);
    let seen: Vec<String> = lent.seen.try_iter().collect();
    assert!(!seen.is_empty());
    assert!(seen.iter().all(|seen| seen == HEADER_SECRET), "{seen:?}");
    let page = lent.linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    let links = Arc::clone(lent.linked.rig.hub.server.links().unwrap());
    let held = lent_mcp().servers.remove(0);
    let (_, before) = held.definition.rsplit_once(LEND_SEPARATOR).unwrap();
    write_mcp(
        HUB_MCP_FILE.get().unwrap(),
        &format!(
            "[mcp.{OPEN}]\nurl = \"{}\"\nallow_private = true\nheaders = {{ {AUTHORIZATION} = \"{HEADER_SECRET}\", {EXTRA_HEADER} = \"{OPEN}\" }}\n",
            held.url
        ),
    );
    let now = lent_to(&links, &lent.linked.id).ok().unwrap().mcp.remove(0);

    let stale = lend(&links, &lent.linked.id, OPEN, None, Some(before));
    let renewed = lend(&links, &lent.linked.id, OPEN, None, Some(&now.digest()));

    assert_eq!(
        stale,
        LeaseOutcome::Refused {
            code: REFUSED_STALE_DEFINITION.to_owned()
        }
    );
    let LeaseOutcome::Granted {
        grant: LeaseGrant::Headers { headers },
        ..
    } = renewed
    else {
        panic!("{renewed:?}");
    };
    assert!(headers.keys().eq([AUTHORIZATION, EXTRA_HEADER]));
    let (text, errors) = (logs.text(), lent.errors.to_string());
    for (surface, shown) in [
        (LOGS, &text),
        (HUB_REPLY, &page.body),
        (SESSION_ERRORS, &errors),
    ] {
        assert!(!shown.contains(HEADER_SECRET), "{SHOWN_SECRET}: {surface}");
    }
    assert_eq!(
        files_holding(lent.linked.node.root(), HEADER_SECRET),
        Vec::<PathBuf>::new()
    );
    println!("{OWN_CONFIG_DONE}");
}

/// The server turns away the access token the hub lent, and the session
/// asks the hub once for another: the hub renews its own sign-in with its
/// refresh token, which never leaves it, and lends the new access token,
/// which the server takes. No token reaches a log, a reply, an error, or a
/// file of the node's.
#[test]
fn a_session_renews_the_hubs_token_once_the_server_turns_it_away() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(RENEWAL_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    let project = TempDir::new().unwrap();
    let lent = LentSession::lending(project.path(), Lending::OAuth { expired: false });

    let called = future::block_on(lent.lookup().call(&json!({}), &CallScope::none()));

    assert!(called.is_ok(), "{called:?}");
    assert_eq!(lent.calls.try_iter().count(), 1);
    let seen: Vec<String> = lent.seen.try_iter().collect();
    assert_eq!(seen.first(), Some(&format!("{BEARER}{ACCESS_SECRET}")));
    assert_eq!(seen.last(), Some(&format!("{BEARER}{RENEWED_SECRET}")));
    assert!(seen.iter().all(|seen| !seen.contains(REFRESH_SECRET)));
    assert_eq!(lent.renewals.try_iter().count(), 1);
    let page = lent.linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    assert_eq!(listed(&listing, OPEN)["sign_in"], SIGNED_IN);
    let (text, errors) = (logs.text(), lent.errors.to_string());
    for secret in [ACCESS_SECRET, RENEWED_SECRET, REFRESH_SECRET] {
        for (surface, shown) in [
            (LOGS, &text),
            (HUB_REPLY, &page.body),
            (SESSION_ERRORS, &errors),
        ] {
            assert!(!shown.contains(secret), "{SHOWN_SECRET}: {surface}");
        }
        assert_eq!(
            files_holding(lent.linked.node.root(), secret),
            Vec::<PathBuf>::new()
        );
    }
    println!("{OWN_CONFIG_DONE}");
}

/// A server the hub turns off for itself still signs its node in: the hub
/// lends its header, or renews its own OAuth sign-in once the server turns
/// the lent token away and lends the new one, though no session of the hub
/// connects to it.
#[test_case(Lending::Headers ; "headers")]
#[test_case(Lending::OAuth { expired: false } ; "oauth")]
fn a_server_off_on_the_hub_still_signs_its_node_in(lending: Lending) {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let project = TempDir::new().unwrap();
    let lent = LentSession::lending_with(project.path(), lending, OFF_ON_HUB);

    let called = future::block_on(lent.lookup().call(&json!({}), &CallScope::none()));

    assert!(called.is_ok(), "{called:?}");
    assert_eq!(lent.calls.try_iter().count(), 1);
    let last = lent.seen.try_iter().last();
    let page = lent.linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    let listed = listed(&listing, OPEN);
    assert_eq!(listed["lendable"], true, "{listed}");
    match lending {
        Lending::OAuth { .. } => {
            assert_eq!(last, Some(format!("{BEARER}{RENEWED_SECRET}")));
            assert_eq!(lent.renewals.try_iter().count(), 1);
            assert_eq!(listed["sign_in"], SIGNED_IN, "{listed}");
        }
        _ => assert_eq!(last.as_deref(), Some(HEADER_SECRET)),
    }
    println!("{OWN_CONFIG_DONE}");
}

/// The server refuses to renew the hub's expired sign-in: the session
/// shows the hub signed out of the server, the hub's list shows its
/// sign-in refused, and the hub never spends that refresh token again,
/// answering the next lease signed out at once. The refusal repeats the
/// refresh token, which reaches no log, reply, or status.
#[test]
fn a_renewal_the_server_refuses_shows_the_server_signed_out_and_is_never_asked_again() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(REFUSED_RENEWAL_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    let project = TempDir::new().unwrap();
    let lent = LentSession::lending(project.path(), Lending::OAuth { expired: true });

    let held = lent_mcp().servers.remove(0).definition;
    let again = lent_mcp_credential(OPEN, &held, None);

    assert_eq!(
        lent.status(),
        Some(McpServerStatus::Failed(
            McpError::HubSignedOut {
                server: OPEN.to_owned()
            }
            .to_string()
        )),
        "{NEVER_SIGNED_OUT}"
    );
    assert_eq!(again, Err(LentMcpRefusal::SignedOut));
    assert_eq!(lent.renewals.try_iter().count(), 1);
    assert!(lent.calls.is_empty());
    let page = lent.linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    let listing: Value = serde_json::from_str(&page.body).unwrap();
    assert_eq!(listed(&listing, OPEN)["sign_in"], SIGN_IN_REFUSED);
    let (text, status) = (logs.text(), format!("{:?}", lent.status()));
    for (surface, shown) in [
        (LOGS, &text),
        (HUB_REPLY, &page.body),
        (SESSION_STATUS, &status),
    ] {
        assert!(!shown.contains(REFRESH_SECRET), "{SHOWN_SECRET}: {surface}");
    }
    println!("{OWN_CONFIG_DONE}");
}

/// The hub assigns `OPEN`, served at `url` and signed in to with OAuth, to
/// a node it manages, and answers the digest of the definition it lends.
fn lending_signed_in(url: &str, hub_file: &Path) -> (Linked, Arc<LinkHub>, String) {
    write_mcp(
        hub_file,
        &format!("[mcp.{OPEN}]\nurl = \"{url}\"\nallow_private = true\n"),
    );
    HUB_MCP_FILE.set(hub_file.to_path_buf()).unwrap();
    let linked = managed(TestNode::local(Arc::default()).with_store());
    sign_hub_in(&linked, url, true);
    let given = change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, false), "add": nodes(&[&linked.id]) }]),
    );
    assert_eq!(outcomes(&given), [outcome(&linked.id, ASSIGNED, None)]);
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let digest = lent_digest(&links, &linked.id);
    (linked, links, digest)
}

/// The digest of the one MCP server the hub lends node `id`.
fn lent_digest(links: &LinkHub, id: &str) -> String {
    lent_to(links, id).ok().unwrap().mcp.remove(0).digest()
}

fn refused(code: &str) -> LeaseOutcome {
    LeaseOutcome::Refused {
        code: code.to_owned(),
    }
}

/// A grant goes with the hub's sign-in its definition names: once someone
/// signs in on the hub again, or signs it out, the hub refuses to lend for
/// the definition the node held. The hub notes the node holding a lease of
/// the server until it takes the server off the node.
#[test]
fn a_hub_sign_in_lends_only_for_the_definition_that_names_it() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let served = serve_mcp(Gate {
        takes: Mutex::new(None),
        renews_to: Some(RENEWED_SECRET),
        held: None,
    });
    let hub_config = TempDir::new().unwrap();
    let (linked, links, first) = lending_signed_in(&served.url, &hub_config.path().join(MCP_FILE));
    let server = McpServerName::new(OPEN).unwrap();

    let granted = lend(&links, &linked.id, OPEN, None, Some(&first));
    let leased = links
        .hub_provider_accounts
        .lent_mcp_servers(&linked.id, now_millis());
    let mut again = load_mcp_auth(&links.store, &server, &served.url).unwrap();
    again.sign_in = Some(McpAuthData::new_sign_in());
    save_mcp_auth(&links.store, &server, &again).unwrap();
    let second = lent_digest(&links, &linked.id);
    let after_sign_in = lend(&links, &linked.id, OPEN, None, Some(&first));
    delete_mcp_auth(&links.store, &server).unwrap();
    let after_sign_out = lend(&links, &linked.id, OPEN, None, Some(&second));

    assert!(
        matches!(granted, LeaseOutcome::Granted { .. }),
        "{NEVER_GRANTED}"
    );
    assert_eq!(leased, [OPEN]);
    assert_ne!(first, second);
    assert_eq!(
        [after_sign_in, after_sign_out],
        [
            refused(REFUSED_STALE_DEFINITION),
            refused(REFUSED_STALE_DEFINITION)
        ]
    );
    assert!(lent_to(&links, &linked.id).ok().unwrap().mcp.is_empty());
    change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, false), "remove": nodes(&[&linked.id]) }]),
    );
    assert_eq!(
        links
            .hub_provider_accounts
            .lent_mcp_servers(&linked.id, now_millis()),
        Vec::<String>::new()
    );
    println!("{OWN_CONFIG_DONE}");
}

/// The hub renews its sign-in to lend `OPEN` while its definition moves to
/// another URL: a lease for the new definition never waits for or takes
/// the token renewed for the old one, and the renewal, once done, lends
/// nothing for a definition the hub no longer holds.
#[test]
fn a_renewal_for_a_definition_the_hub_replaced_lends_no_token() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let ((arrived, renewing), (release, released)) = (flume::unbounded(), flume::unbounded());
    let served = serve_mcp(Gate {
        takes: Mutex::new(None),
        renews_to: Some(RENEWED_SECRET),
        held: Some(Held { arrived, released }),
    });
    let hub_config = TempDir::new().unwrap();
    let hub_file = hub_config.path().join(MCP_FILE);
    let (linked, links, before) = lending_signed_in(&served.url, &hub_file);

    let (renewed, moved) = thread::scope(|scope| {
        let renewing_before = scope.spawn(|| lend(&links, &linked.id, OPEN, None, Some(&before)));
        renewing.recv_timeout(WAIT).expect(NEVER_RENEWING);
        write_mcp(
            &hub_file,
            &format!(
                "[mcp.{OPEN}]\nurl = \"{}{MOVED_PATH}\"\nallow_private = true\noauth = {{ client_id = \"{CLIENT_ID}\" }}\n",
                served.url
            ),
        );
        let after = lent_digest(&links, &linked.id);
        let moved = lend(&links, &linked.id, OPEN, None, Some(&after));
        release.send(()).unwrap();
        (renewing_before.join().unwrap(), moved)
    });

    assert_eq!(
        [renewed, moved],
        [refused(REFUSED_STALE_DEFINITION), refused(LEASE_SIGNED_OUT)]
    );
    assert_eq!(served.renewals.try_iter().count(), 1);
    assert_eq!(
        links
            .hub_provider_accounts
            .lent_mcp_servers(&linked.id, now_millis()),
        Vec::<String>::new()
    );
    println!("{OWN_CONFIG_DONE}");
}

/// A call bound to the lent server before its lend ends, however it ends,
/// never reaches the server: not once the hub takes it off the node, nor
/// once the link drops, nor when the project's own file no longer loads,
/// nor once the hub removes the node.
#[test_case(UNASSIGNED ; "unassigned")]
#[test_case(DISCONNECTED ; "disconnected")]
#[test_case(LOCAL_FILE_BROKEN ; "local_file_broken")]
#[test_case(REMOVAL ; "removal")]
fn a_call_bound_before_a_lend_ends_never_reaches_the_server(ending: &str) {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(thread::current().name().unwrap(), &[]);
        return;
    }
    let project = TempDir::new().unwrap();
    let lent = LentSession::start(project.path());
    let bound = lent.lookup();
    let links = Arc::clone(lent.linked.rig.hub.server.links().unwrap());
    let tenure = tenures(&links).unwrap()[&lent.linked.id].clone();

    match ending {
        UNASSIGNED => lent.unassign(),
        LOCAL_FILE_BROKEN => {
            fs::create_dir_all(project.path().join(PROJECT_DIR)).unwrap();
            fs::write(project.path().join(PROJECT_DIR).join(MCP_FILE), BROKEN_TOML).unwrap();
            lent.unassign();
        }
        REMOVAL => {
            assert_eq!(
                lent.linked.rig.remove(&lent.linked.id),
                StatusCode::NO_CONTENT
            );
            let held = links
                .hub_provider_accounts
                .mcp(&lent.linked.id, Some(&tenure));
            assert!(held.is_ok_and(|held| held.is_empty()));
        }
        _ => lent.linked.open.lose(),
    }
    lent.until(NEVER_DROPPED, |source| source.is_none());

    let called = future::block_on(bound.call(&json!({}), &CallScope::none()));
    assert!(
        matches!(called, Err(McpError::Withdrawn { .. })),
        "{called:?}"
    );
    assert!(lent.calls.is_empty());
    assert!(lent_mcp().servers.is_empty());
    println!("{OWN_CONFIG_DONE}");
}

/// An MCP assignment that found the node paired before a removal took its
/// turn saves first, and the removal takes it back, so the node, paired
/// again, holds no server it held before.
#[test]
fn an_mcp_assignment_checked_before_a_removal_is_gone_once_the_node_pairs_again() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(BARRIER_TEST, &[]);
        return;
    }
    write_mcp(
        &global_config_dir().unwrap().join(MCP_FILE),
        &format!("[mcp.{OPEN}]\nurl = \"{OPEN_URL}\"\n"),
    );
    let linked = managed(TestNode::local(Arc::default()));
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let tenure = tenures(&links).unwrap()[&linked.id].clone();
    let checked = hold(&links, Pause::Checked);
    let removing = hold(&links, Pause::Removing);

    let removed = thread::scope(|scope| {
        let giving = scope.spawn(|| {
            change_now(
                &linked.rig,
                json!([{ "resource": mcp(OPEN, true), "add": nodes(&[&linked.id]) }]),
            )
        });
        checked.wait();
        let removal = scope.spawn(|| linked.rig.remove(&linked.id));
        removing.wait();
        removing.wait();
        checked.wait();
        assert_eq!(
            outcomes(&giving.join().unwrap()),
            [outcome(&linked.id, ASSIGNED, None)]
        );
        removal.join().unwrap()
    });
    linked.node.ended(linked.open);
    let _open = linked.node.pair(&linked.rig.invite()).unwrap();

    assert_eq!(removed, StatusCode::NO_CONTENT);
    let held = links
        .hub_provider_accounts
        .mcp(&linked.id, Some(&tenure))
        .unwrap();
    assert!(held.is_empty(), "{held:?}");
    println!("{OWN_CONFIG_DONE}");
}

/// How the hub's server `OPEN` signs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lending {
    Keyless,
    /// Without a sign-in, at a URL the hub's `mcp.toml` reads from
    /// [`URL_VARIABLE`] in the `.env` beside it.
    HiddenUrl,
    /// With an `Authorization` header of [`HEADER_SECRET`].
    Headers,
    /// With the hub's own OAuth sign-in, whose access token is
    /// [`ACCESS_SECRET`] and whose refresh token [`REFRESH_SECRET`]: one
    /// the server turns away, renewed to [`RENEWED_SECRET`], or, when
    /// `expired`, one that expired and whose renewal the server refuses.
    OAuth {
        expired: bool,
    },
}

/// A node its hub lends `OPEN`, served on a loopback port, and a session
/// in a project that runs the lent server's tools, rereading its servers
/// each time those the node takes change.
struct LentSession {
    linked: Linked,
    /// Where `OPEN` is served.
    url: String,
    session: McpHandle,
    errors: McpConfigErrors,
    calls: Receiver<()>,
    seen: Receiver<String>,
    renewals: Receiver<String>,
    runtime: Runtime,
    _stop: DropGuard,
    _hub_config: TempDir,
}

impl LentSession {
    fn start(project: &Path) -> Self {
        Self::lending(project, Lending::Keyless)
    }

    fn lending(project: &Path, lending: Lending) -> Self {
        Self::lending_with(project, lending, "")
    }

    /// Lends `OPEN` as [`Self::lending`] does, with `more` written in its
    /// table of the hub's `mcp.toml`.
    fn lending_with(project: &Path, lending: Lending, more: &str) -> Self {
        let served = serve_mcp(Gate {
            takes: Mutex::new(match lending {
                Lending::Keyless | Lending::HiddenUrl => None,
                Lending::Headers => Some(HEADER_SECRET.to_owned()),
                Lending::OAuth { .. } => Some(format!("{BEARER}{RENEWED_SECRET}")),
            }),
            renews_to: (lending == Lending::OAuth { expired: false }).then_some(RENEWED_SECRET),
            held: None,
        });
        let hub_config = TempDir::new().unwrap();
        let hub_file = hub_config.path().join(MCP_FILE);
        let headers = match lending {
            Lending::Headers => format!("headers = {{ {AUTHORIZATION} = \"{HEADER_SECRET}\" }}\n"),
            _ => String::new(),
        };
        let url = match lending {
            Lending::HiddenUrl => served.url.replace(ENDPOINT_PATH, HIDDEN_PATH),
            _ => served.url.clone(),
        };
        let written = if lending == Lending::HiddenUrl {
            place_url(&hub_file, Some(&url));
            URL_REFERENCE.to_owned()
        } else {
            url.clone()
        };
        write_mcp(
            &hub_file,
            &format!("[mcp.{OPEN}]\nurl = \"{written}\"\nallow_private = true\n{headers}{more}"),
        );
        HUB_MCP_FILE.set(hub_file).unwrap();
        let linked = managed(TestNode::local(Arc::default()).with_store());
        if let Lending::OAuth { expired } = lending {
            sign_hub_in(&linked, &served.url, expired);
        }
        let leases = leases(&linked);
        install_hub_leases(Arc::clone(&leases) as Arc<dyn HubLeases>);
        let mut lent_changes = leases.mcp_changes();
        let runtime = Runtime::new().unwrap();
        change_now(
            &linked.rig,
            json!([{ "resource": mcp(OPEN, matches!(lending, Lending::Keyless | Lending::HiddenUrl)), "add": nodes(&[&linked.id]) }]),
        );
        runtime
            .block_on(async { time::timeout(WAIT, lent_changes.changed()).await })
            .expect(NEVER_LENT)
            .unwrap();
        assert!(
            lent_mcp()
                .servers
                .iter()
                .map(|server| &server.name)
                .eq([OPEN])
        );
        let space = SpaceContext::detached();
        let (session, errors) = future::block_on(start_with_extra(project, Vec::new(), &space));
        let stop = CancellationToken::new();
        runtime.spawn(reread_lent_mcp(
            leases.mcp_changes(),
            Arc::new(Sessions(session.clone())),
            stop.clone(),
        ));
        let lent = Self {
            linked,
            url,
            session,
            errors,
            calls: served.calls,
            seen: served.seen,
            renewals: served.renewals,
            runtime,
            _stop: stop.drop_guard(),
            _hub_config: hub_config,
        };
        lent.until(NEVER_RAN, |source| source == Some(McpConfigSource::Hub));
        lent
    }

    fn status(&self) -> Option<McpServerStatus> {
        self.session
            .reader()
            .load()
            .infos
            .iter()
            .find(|info| info.name == OPEN)
            .map(|info| info.status.clone())
    }

    /// The lent server's tool, bound as a session binds it before a call.
    fn lookup(&self) -> McpToolBinding {
        self.session.bind_tool(&format!("{OPEN}.{TOOL}")).unwrap()
    }

    fn unassign(&self) {
        change_now(
            &self.linked.rig,
            json!([{ "resource": mcp(OPEN, true), "remove": nodes(&[&self.linked.id]) }]),
        );
    }

    /// Waits, woken by each change the session publishes, until `holds`
    /// takes where its server named `OPEN` comes from, `None` without one,
    /// once that server no longer connects, with its tool if it runs.
    fn until(&self, why: &str, holds: impl Fn(Option<McpConfigSource>) -> bool) {
        let reader = self.session.reader();
        loop {
            let changed = reader.changed();
            let snapshot = reader.load();
            let server = snapshot.infos.iter().find(|info| info.name == OPEN);
            let settled = server.is_none_or(|info| match info.status {
                McpServerStatus::Connecting => false,
                McpServerStatus::Running => info.tool_count == 1,
                _ => true,
            });
            if settled && holds(server.map(|info| info.review.config_source)) {
                return;
            }
            self.runtime
                .block_on(async { time::timeout(WAIT, changed).await })
                .expect(why);
        }
    }
}

/// The running sessions of a node, all sharing `0`.
struct Sessions(McpHandle);

impl HostSessions for Sessions {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        Some(Vec::new())
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        Some(HostClaim::new(|_, _| IdleClose::Closed))
    }

    fn stopping(&self, _: &[SessionId]) -> Vec<SessionId> {
        Vec::new()
    }
}

impl AcpConnector for Sessions {
    fn connect(&self, _: AcpInput, _: AcpOutput, _: usize, _: Option<String>) -> Option<u64> {
        None
    }

    fn shutdown(&self) -> Result<(), AcpStopError> {
        Ok(())
    }

    fn mcp_servers(&self) -> BoxFuture<'static, Vec<McpServerSet>> {
        let set = McpServerSet {
            handle: self.0.clone(),
            sessions: 1,
        };
        Box::pin(async move { vec![set] })
    }
}

/// Signs the hub in to `OPEN` at `url` as a web sign-in on the hub would,
/// with a token endpoint on the server's own origin, and an access token
/// that already expired when `expired`.
fn sign_hub_in(linked: &Linked, url: &str, expired: bool) {
    let links = linked.rig.hub.server.links().unwrap();
    let origin = url.strip_suffix(ENDPOINT_PATH).unwrap();
    let data = McpAuthData {
        server_url: url.to_owned(),
        tokens: Some(OAuthTokens {
            access: ACCESS_SECRET.to_owned(),
            refresh: REFRESH_SECRET.to_owned(),
            expires: if expired {
                0
            } else {
                now_millis() + TOKEN_LIFETIME_MS
            },
            refresh_expires: None,
            account_id: None,
        }),
        client_id: CLIENT_ID.to_owned(),
        client_secret: None,
        client_secret_expires_at: None,
        redirect_uri: None,
        token_endpoint: Some(format!("{origin}{TOKEN_PATH}")),
        issuer: None,
        sign_in: None,
    };
    save_mcp_auth(&links.store, &McpServerName::new(OPEN).unwrap(), &data).unwrap();
}

/// What the test server takes: the `Authorization` value every MCP request
/// must carry, any while `None`, and the access token its token endpoint
/// renews to, which then is the one it takes, refusing every renewal while
/// `None` with a description that repeats what it was sent. A renewal waits
/// for `held` to release it, when there is one.
struct Gate {
    takes: Mutex<Option<String>>,
    renews_to: Option<&'static str>,
    held: Option<Held>,
}

/// Where the token endpoint tells a renewal arrived, and waits to answer
/// it.
struct Held {
    arrived: Sender<()>,
    released: Receiver<()>,
}

/// Where the test server answers, and what it saw: each tool call, the
/// `Authorization` value of each MCP request, and the body of each renewal.
struct Served {
    url: String,
    calls: Receiver<()>,
    seen: Receiver<String>,
    renewals: Receiver<String>,
}

/// What the test server tells of what it saw.
struct Seeing {
    called: Sender<()>,
    seen: Sender<String>,
    renewed: Sender<String>,
}

/// A remote MCP server on a loopback port with one tool, speaking the
/// legacy protocol, behind `gate`, with its token endpoint at
/// [`TOKEN_PATH`].
fn serve_mcp(gate: Gate) -> Served {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}{ENDPOINT_PATH}", listener.local_addr().unwrap());
    let ((called, calls), (seen_tx, seen), (renewed, renewals)) =
        (flume::unbounded(), flume::unbounded(), flume::unbounded());
    let (gate, seeing) = (
        Arc::new(gate),
        Arc::new(Seeing {
            called,
            seen: seen_tx,
            renewed,
        }),
    );
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let (gate, seeing) = (Arc::clone(&gate), Arc::clone(&seeing));
            thread::spawn(move || answer(stream, &gate, &seeing));
        }
    });
    Served {
        url,
        calls,
        seen,
        renewals,
    }
}

fn answer(stream: TcpStream, gate: &Gate, seeing: &Seeing) {
    let Some(request) = read_request(&stream) else {
        return;
    };
    if request.path == TOKEN_PATH {
        let asked = String::from_utf8_lossy(&request.body).into_owned();
        let _ = seeing.renewed.send(asked.clone());
        if let Some(held) = &gate.held {
            let _ = held.arrived.send(());
            let _ = held.released.recv_timeout(WAIT);
        }
        let (status, reply) = match gate.renews_to {
            Some(token) => {
                *gate.takes.lock().unwrap() = Some(format!("{BEARER}{token}"));
                (
                    200,
                    json!({ "access_token": token, "token_type": "Bearer", "expires_in": TOKEN_LIFETIME_MS / 1000 }),
                )
            }
            None => (
                400,
                json!({ "error": INVALID_GRANT, "error_description": asked }),
            ),
        };
        return respond(stream, status, &reply);
    }
    if let Some(authorization) = &request.authorization {
        let _ = seeing.seen.send(authorization.clone());
    }
    let takes = gate.takes.lock().unwrap().clone();
    if takes.is_some() && request.authorization != takes {
        return respond(stream, 401, &Value::Null);
    }
    let rpc: Value = serde_json::from_slice(&request.body).unwrap_or_default();
    let id = rpc["id"].clone();
    let (status, reply) = match (request.method.as_str(), rpc["method"].as_str()) {
        ("POST", Some(DISCOVER)) => (
            200,
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": METHOD_NOT_FOUND, "message": DISCOVER } }),
        ),
        ("POST", Some(INITIALIZE)) => (
            200,
            json!({ "jsonrpc": "2.0", "id": id, "result": {
                "protocolVersion": LEGACY_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": OPEN, "version": "1" },
            } }),
        ),
        ("POST", Some(TOOLS_LIST)) => (
            200,
            json!({ "jsonrpc": "2.0", "id": id, "result": { "tools": [
                { "name": TOOL, "inputSchema": { "type": "object" } },
            ] } }),
        ),
        ("POST", Some(TOOLS_CALL)) => {
            let _ = seeing.called.send(());
            (
                200,
                json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [] } }),
            )
        }
        ("POST", Some(_)) if id.is_null() => (202, Value::Null),
        ("POST", Some(called)) => (
            200,
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": METHOD_NOT_FOUND, "message": called } }),
        ),
        _ => (405, Value::Null),
    };
    respond(stream, status, &reply);
}

fn respond(mut stream: TcpStream, status: u16, reply: &Value) {
    let body = if reply.is_null() {
        String::new()
    } else {
        reply.to_string()
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

/// One HTTP request the test server read.
struct Request {
    method: String,
    path: String,
    authorization: Option<String>,
    body: Vec<u8>,
}

fn read_request(stream: &TcpStream) -> Option<Request> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut words = line.split_whitespace();
    let (method, path) = (words.next()?.to_owned(), words.next()?.to_owned());
    let (mut length, mut authorization) = (0, None);
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header.trim().is_empty() {
            break;
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case(CONTENT_LENGTH.as_str()) {
            length = value.trim().parse().ok()?;
        } else if name.eq_ignore_ascii_case(AUTHORIZATION) {
            authorization = Some(value.trim().to_owned());
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Request {
        method,
        path,
        authorization,
        body,
    })
}

/// Every file under `root` that holds `secret`.
fn files_holding(root: &Path, secret: &str) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .flatten()
        .flat_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                files_holding(&path, secret)
            } else {
                fs::read(&path)
                    .ok()
                    .filter(|bytes| {
                        bytes
                            .windows(secret.len())
                            .any(|window| window == secret.as_bytes())
                    })
                    .map(|_| path)
                    .into_iter()
                    .collect()
            }
        })
        .collect()
}
