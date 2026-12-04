//! The hub's remote MCP servers lent to the nodes it manages: which of them
//! may leave the hub, assigning them in bulk, the node refusing one under a
//! name of its own, and a session on the node running a lent server's tools
//! until the hub takes it off.

use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::thread;

use caudra_agent::mcp::config::{McpConfigSource, McpServerStatus};
use caudra_agent::mcp::{McpHandle, McpServerSet, start_with_extra};
use caudra_config::PROJECT_DIR;
use caudra_config::config_version::CONFIG_VERSION_KEY;
use caudra_config::global_config_dir;
use caudra_config::mcp::{MCP_FILE, MCP_VERSION};
use caudra_link::control::REFUSED_NAME_TAKEN;
use caudra_providers::accounts::hub::{HubCredentials, install_hub_credentials, lent_mcp};
use caudra_storage::id::SessionId;
use caudra_storage::sessions::OpenSession;
use futures_lite::future;
use futures_util::future::BoxFuture;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;

use super::hub_accounts::{leases, managed};
use super::hub_assignments::{
    ASSIGNED, REFUSED, REMOVED, assignments, body, change_now, holding, nodes, outcome, outcomes,
};
use super::{TestNode, eventually};
use crate::link::headless::reread_lent_mcp;
use crate::link::hub_accounts::lent_to;
use crate::link::hub_mcp::{HUB_MCP_FILE, SIGNS_IN_KIND, STDIO_KIND, UNKNOWN_MCP_KIND};
use crate::link::hub_providers::REFERENCE_KIND;
use crate::test_logs::capture_logs;
use crate::test_server::{OWN_CONFIG_DONE, OWN_CONFIG_ENV, in_own_config};
use crate::{AcpConnector, AcpInput, AcpOutput, AcpStopError, HostClaim, HostSessions, IdleClose};

const HUB_MCP_PATH: &str = "/api/hub-mcp";
const LISTING_TEST: &str = "link::tests::hub_mcp::a_hub_lends_only_a_keyless_remote_server_and_its_node_refuses_its_own_name";
const SESSION_TEST: &str =
    "link::tests::hub_mcp::a_session_runs_a_lent_servers_tools_until_the_hub_takes_it_off";
const OPEN: &str = "manuals";
const KEYED: &str = "keyed";
const LOCAL: &str = "local";
const REFERENCED: &str = "referenced";
const MISSING: &str = "missing";
const OPEN_URL: &str = "https://manuals.example.com/mcp";
const HEADER_SECRET: &str = "Bearer sk-canary-mcp-header";
const NOT_LEASABLE: &str = "not_leasable";
const MCP_LINE: &str = "changed which hub MCP servers a node may use";
const TOOL: &str = "lookup";
const ENDPOINT_PATH: &str = "/mcp";
const DISCOVER: &str = "server/discover";
const INITIALIZE: &str = "initialize";
const TOOLS_LIST: &str = "tools/list";
const LEGACY_VERSION: &str = "2025-03-26";
const METHOD_NOT_FOUND: i64 = -32601;
const NEVER_REFUSED: &str = "the hub never heard the node refuse its server";
const NEVER_LENT: &str = "the node never took the hub's server";
const NEVER_RAN: &str = "the session never ran the lent server's tools";
const NEVER_DROPPED: &str = "the session kept the server the hub took off";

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
/// sends a header, a stdio one, and one whose URL reads a variable. Only
/// the first may leave the hub, its list never shows a header, and the
/// node, which shares that file in this process, refuses the lent server
/// under its own server's name.
#[test]
fn a_hub_lends_only_a_keyless_remote_server_and_its_node_refuses_its_own_name() {
    if env::var_os(OWN_CONFIG_ENV).is_none() {
        in_own_config(LISTING_TEST, &[]);
        return;
    }
    let logs = capture_logs();
    write_mcp(
        &global_config_dir().unwrap().join(MCP_FILE),
        &format!(
            "[mcp.{OPEN}]\nurl = \"{OPEN_URL}\"\n\
             [mcp.{KEYED}]\nurl = \"{OPEN_URL}\"\nheaders = {{ Authorization = \"{HEADER_SECRET}\" }}\n\
             [mcp.{LOCAL}]\ncommand = [\"manuals-server\"]\n\
             [mcp.{REFERENCED}]\nurl = \"{{env:MCP_URL}}\"\n"
        ),
    );
    let linked = managed(TestNode::local(Arc::default()).with_store());

    let given = change_now(
        &linked.rig,
        json!([
            { "resource": mcp(OPEN, true), "add": nodes(&[&linked.id]) },
            { "resource": mcp(KEYED, true), "add": nodes(&[&linked.id]) },
            { "resource": mcp(LOCAL, true), "add": nodes(&[&linked.id]) },
            { "resource": mcp(REFERENCED, true), "add": nodes(&[&linked.id]) },
            { "resource": mcp(MISSING, true), "add": nodes(&[&linked.id]) },
        ]),
    );

    assert_eq!(
        outcomes(&given),
        [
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
        reasons[1..4],
        [
            &json!(SIGNS_IN_KIND),
            &json!(STDIO_KIND),
            &json!(REFERENCE_KIND)
        ]
    );
    let held = holding(&given, &linked.id)["mcp"].clone();
    assert_eq!(held[0]["name"], OPEN);
    assert_eq!(held[0]["keyless"], true);
    assert_eq!(held[0]["by"]["kind"], "device");
    let links = Arc::clone(linked.rig.hub.server.links().unwrap());
    let lent: Vec<String> = lent_to(&links, &linked.id)
        .ok()
        .unwrap()
        .mcp
        .into_iter()
        .map(|server| server.name)
        .collect();
    assert_eq!(lent, [OPEN]);
    eventually(NEVER_REFUSED, || {
        holding(&assignments(&linked.rig), &linked.id)["refused_mcp"]
            == json!([{ "name": OPEN, "code": REFUSED_NAME_TAKEN }])
    });

    let page = linked.rig.send(Method::GET, HUB_MCP_PATH, None);
    assert_eq!(page.status, StatusCode::OK, "{}", page.body);
    let page: Value = serde_json::from_str(&page.body).unwrap();
    let open = listed(&page, OPEN);
    assert_eq!(open["lendable"], true);
    assert_eq!(open["url"], OPEN_URL);
    assert_eq!(open["nodes"], json!([linked.id]));
    for (name, unlendable) in [
        (KEYED, SIGNS_IN_KIND),
        (LOCAL, STDIO_KIND),
        (REFERENCED, REFERENCE_KIND),
    ] {
        let server = listed(&page, name);
        assert_eq!(server["lendable"], false, "{server}");
        assert_eq!(server["unlendable"], unlendable, "{server}");
        assert_eq!(server["nodes"], json!([]), "{server}");
    }

    let taken = change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, true), "remove": nodes(&[&linked.id]) }]),
    );

    assert_eq!(outcomes(&taken), [outcome(&linked.id, REMOVED, None)]);
    assert!(lent_to(&links, &linked.id).is_ok_and(|lending| lending.mcp.is_empty()));
    let text = logs.text();
    let audited: Vec<&str> = text
        .lines()
        .filter(|line| line.contains(MCP_LINE))
        .collect();
    assert_eq!(audited.len(), 2, "{text}");
    assert!(audited.iter().all(|line| line.contains(OPEN)), "{text}");
    for shown in [&text, &given.body, &taken.body] {
        assert!(!shown.contains(HEADER_SECRET), "the header in {shown}");
    }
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
    let url = serve_mcp();
    let hub_config = TempDir::new().unwrap();
    let hub_file = hub_config.path().join(MCP_FILE);
    write_mcp(
        &hub_file,
        &format!("[mcp.{OPEN}]\nurl = \"{url}\"\nallow_private = true\n"),
    );
    HUB_MCP_FILE.set(hub_file).unwrap();
    let project = TempDir::new().unwrap();
    write_mcp(
        &project.path().join(PROJECT_DIR).join(MCP_FILE),
        &format!("[mcp.{OPEN}]\ncommand = [\"project-manuals\"]\n"),
    );
    let linked = managed(TestNode::local(Arc::default()).with_store());
    let leases = leases(&linked);
    install_hub_credentials(Arc::clone(&leases) as Arc<dyn HubCredentials>);
    let changes = leases.mcp_changes();
    change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, true), "add": nodes(&[&linked.id]) }]),
    );
    eventually(NEVER_LENT, || {
        lent_mcp()
            .servers
            .iter()
            .map(|server| &server.name)
            .eq([OPEN])
    });

    let (session, errors) = future::block_on(start_with_extra(project.path(), Vec::new()));
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let stop = CancellationToken::new();
    runtime.spawn(reread_lent_mcp(
        changes,
        Arc::new(Sessions(session.clone())),
        stop.clone(),
    ));

    assert!(errors.to_string().contains(OPEN), "{errors}");
    eventually(NEVER_RAN, || {
        session.reader().load().infos.iter().any(|info| {
            info.name == OPEN
                && info.review.config_source == McpConfigSource::Hub
                && info.status == McpServerStatus::Running
                && info.tool_count == 1
        })
    });
    change_now(
        &linked.rig,
        json!([{ "resource": mcp(OPEN, true), "remove": nodes(&[&linked.id]) }]),
    );
    eventually(NEVER_DROPPED, || {
        session
            .reader()
            .load()
            .infos
            .iter()
            .any(|info| info.name == OPEN && info.review.config_source == McpConfigSource::Project)
    });
    stop.cancel();
    println!("{OWN_CONFIG_DONE}");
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

/// A remote MCP server on a loopback port with one tool, speaking the
/// legacy protocol. Answers the URL it serves at.
fn serve_mcp() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}{ENDPOINT_PATH}", listener.local_addr().unwrap());
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            thread::spawn(move || answer(stream));
        }
    });
    url
}

fn answer(mut stream: TcpStream) {
    let Some((method, request)) = read_request(&stream) else {
        return;
    };
    let id = request["id"].clone();
    let (status, reply) = match (method.as_str(), request["method"].as_str()) {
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
        ("POST", Some(_)) if id.is_null() => (202, Value::Null),
        ("POST", Some(called)) => (
            200,
            json!({ "jsonrpc": "2.0", "id": id, "error": { "code": METHOD_NOT_FOUND, "message": called } }),
        ),
        _ => (405, Value::Null),
    };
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

/// The method and JSON body of one HTTP request.
fn read_request(stream: &TcpStream) -> Option<(String, Value)> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let method = line.split_whitespace().next()?.to_owned();
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).ok()? == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().ok()?;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some((method, serde_json::from_slice(&body).unwrap_or_default()))
}
