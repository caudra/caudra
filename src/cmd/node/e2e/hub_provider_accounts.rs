//! A hub lends one of its provider accounts to a linked node, whose agent signs a
//! real request to a provider with it, and the secret reaches neither the
//! node's disk, its session database included, nor any log line.

use std::env;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use caudra_config::config_file::CONFIG_VERSION;
use caudra_config::providers::PROVIDERS_FORMAT;
use caudra_serve::{HeadlessNode, LinkStore, NodeClaim, NodeLabel, pair_hub};
use caudra_storage::StateDir;
use caudra_storage::auth::ProviderCredentials;
use caudra_storage::provider_accounts::{
    AccountIdentity, ProviderAccountId, ProviderAccountName, StoredProviderAccount, StoredSecret,
    save_provider_account,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_storage::{log, paths};
use clap::Parser;
use http::header::{AUTHORIZATION, CONTENT_TYPE, IF_MATCH, ORIGIN};
use http::{Method, Request};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};
use tokio::time;

use super::{
    AGENT_CHUNK, ANY_PORT, BEARER, END_TURN, HOME_ENV, HTTP_SCHEME, HUB_LABEL, Hub,
    INVITATIONS_PATH, JSON_TYPE, LOOPBACK, NEW_SESSION, NODE_NAME, NODES_PATH, PROJECT_DIRECTORY,
    PROMPT, ROOT_DIRECTORY, answer, chunks, eventually, git_init, isolated, node_parts,
    private_dir,
};
use crate::cli::Cli;
use crate::cmd::acp;
use crate::setup;
use crate::startup::Startup;

const PROVIDER: &str = "tensorx";
const MODEL: &str = "tensorx/z-ai/glm-5.2";
const WORK: &str = "work";
const LENT_SLOT: &str = "work-hub";
const CANARY: &str = "sk-fixture-canary-0b5e7f";
const CREATED_AT: u64 = 1_767_225_600_000;
const ASKED: &str = "Answer with the hub's provider account.";
const ANSWERED: &str = "Answered on the hub's provider account.";
const BUFFER_BYTES: usize = 8192;
const HEAD_END: &[u8] = b"\r\n\r\n";
const CONTENT_LENGTH: &str = "content-length:";
const AUTHORIZATION_LINE: &str = "authorization:";
const NEVER_LENT: &str = "the node never listed the hub's provider account as signed in";
const IO_BUDGET: Duration = Duration::from_secs(5);
const LOG_FLUSH: Duration = Duration::from_secs(5);
const HUB_PROVIDER_ACCOUNTS_SUFFIX: &str = "/hub-provider-accounts";
const NODE_PROVIDER_ACCOUNTS_SUFFIX: &str = "/manage/provider-accounts";
const API_KEY_KIND: &str = "api_key";
const TRACE_LINE: &str = "\"level\":\"TRACE\"";
/// The node's trace line where it takes the lent key, so the canary search
/// covers the most detailed output of the code that held it.
const HELD_LEASE_TRACE: &str = "holding what a hub lent";

/// An OpenAI-compatible provider on loopback that answers [`ANSWERED`] to
/// every request, and keeps the `Authorization` header each one carried.
fn fake_provider(runtime: &Runtime) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = runtime
        .block_on(TcpListener::bind(SocketAddr::from((LOOPBACK, ANY_PORT))))
        .unwrap();
    let address = listener.local_addr().unwrap();
    let heard = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&heard);
    runtime.spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let kept = Arc::clone(&kept);
            tokio::spawn(async move {
                let _ = time::timeout(IO_BUDGET, answer_one(socket, kept)).await;
            });
        }
    });
    (format!("{HTTP_SCHEME}{address}/v1"), heard)
}

async fn answer_one(mut socket: TcpStream, heard: Arc<Mutex<Vec<String>>>) {
    let mut bytes = Vec::new();
    let mut chunk = [0; BUFFER_BYTES];
    let head = loop {
        let Ok(count) = socket.read(&mut chunk).await else {
            return;
        };
        if count == 0 {
            return;
        }
        bytes.extend_from_slice(&chunk[..count]);
        let Some(end) = bytes
            .windows(HEAD_END.len())
            .position(|window| window == HEAD_END)
        else {
            continue;
        };
        let head = String::from_utf8_lossy(&bytes[..end]).into_owned();
        let length = header(&head, CONTENT_LENGTH)
            .and_then(|length| length.parse::<usize>().ok())
            .unwrap_or(0);
        if bytes.len() >= end + HEAD_END.len() + length {
            break head;
        }
    };
    heard
        .lock()
        .unwrap()
        .push(header(&head, AUTHORIZATION_LINE).unwrap_or_default());
    let delta = json!({ "id": PROVIDER, "choices": [{ "index": 0, "delta": { "content": ANSWERED }, "finish_reason": null }] });
    let done = json!({ "id": PROVIDER, "choices": [{ "index": 0, "delta": {}, "finish_reason": "stop" }], "usage": { "prompt_tokens": 1, "completion_tokens": 1 } });
    let body = format!("data: {delta}\n\ndata: {done}\n\ndata: [DONE]\n\n");
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(reply.as_bytes()).await;
}

/// The value of header `name`, lowercase with its colon, in `head`.
fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        line.to_ascii_lowercase()
            .starts_with(name)
            .then(|| line[name.len()..].trim().to_owned())
    })
}

/// A built-in provider at `base_url`, with no key of the node's own, and a
/// log that keeps every level. Hub and node share this process's
/// `providers.toml`, where a custom provider would be the node's own and
/// refuse the hub's definition of it.
fn configure(base_url: &str) {
    let config = paths::config_dir_path().unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::write(
        config.join("caudra.toml"),
        format!("version = {CONFIG_VERSION}\n[storage]\nlog_level = \"trace\"\n"),
    )
    .unwrap();
    fs::write(
        config.join("providers.toml"),
        format!(
            r#"version = {}
[{PROVIDER}]
base_url = "{base_url}"
"#,
            PROVIDERS_FORMAT.latest
        ),
    )
    .unwrap();
}

/// Stores [`CANARY`] in the hub's vault as its [`PROVIDER`] provider account.
fn vault(hub_state: &StateDir) {
    save_provider_account(
        hub_state,
        &ProviderAccountId::new(PROVIDER, ProviderAccountName::new(WORK).unwrap()),
        &StoredProviderAccount {
            secret: StoredSecret::ApiKey(ProviderCredentials {
                api_key: CANARY.into(),
                host: None,
                origin: None,
            }),
            identity: AccountIdentity::default(),
            created_at: CREATED_AT,
        },
    )
    .unwrap();
}

/// Lets `node` use the hub's provider account, against the list's revision.
fn assign(hub: &Hub, node: &str) {
    let path = format!("{NODES_PATH}/{node}{HUB_PROVIDER_ACCOUNTS_SUFFIX}");
    let listed = hub.json(Method::GET, &path, None);
    let request = Request::put(format!("{HTTP_SCHEME}{}{path}", hub.address))
        .header(AUTHORIZATION, format!("{BEARER}{}", hub.token))
        .header(ORIGIN, hub.origin())
        .header(CONTENT_TYPE, JSON_TYPE)
        .header(
            IF_MATCH,
            format!("\"{}\"", listed["revision"].as_str().unwrap()),
        )
        .body(
            json!({ "assigned": [{ "provider": PROVIDER, "provider_account": WORK }] }).to_string(),
        )
        .unwrap();
    let reply = hub.http.send_blocking(request).unwrap();
    assert!(reply.status().is_success(), "{}", reply.status());
}

/// Whether the node lists the hub's provider account signed in with a key, which it
/// does once it holds the lease.
fn lent(hub: &Hub, node: &str) -> bool {
    let listed = hub.json(
        Method::GET,
        &hub.at(node, NODE_PROVIDER_ACCOUNTS_SUFFIX),
        None,
    );
    listed["providers"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|provider| provider["accounts"].as_array().into_iter().flatten())
        .any(|provider_account| {
            provider_account["name"] == LENT_SLOT && provider_account["kind"] == API_KEY_KIND
        })
}

/// Every file under `root`, read whole.
fn files_under(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries {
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

#[test]
fn a_lent_key_signs_the_nodes_request_and_never_reaches_its_disk_or_logs() {
    isolated(|| {
        let runtime = Builder::new_current_thread().enable_all().build().unwrap();
        let (base_url, heard) = fake_provider(&runtime);
        configure(&base_url);
        let storage = StateDir::resolve().unwrap();
        let mut cli = Cli::try_parse_from(["caudra", "node"]).unwrap();
        cli.startup = Startup::load().unwrap();
        let served = acp::prepare(
            Some(MODEL),
            &cli,
            storage.clone(),
            setup::MODE_NODE,
            Instant::now(),
        )
        .unwrap();
        let hub_state_root = private_dir();
        let hub_state = StateDir::from_path(hub_state_root.path().canonicalize().unwrap());
        vault(&hub_state);
        let mut hub = Hub::start(&hub_state, ANY_PORT);
        let store = LinkStore::open(storage.persistent_path()).unwrap();
        let invitation = hub.json(Method::POST, INVITATIONS_PATH, None);
        pair_hub(
            &store,
            invitation["urls"][0].as_str().unwrap(),
            Some(HUB_LABEL),
            true,
        )
        .unwrap();
        let node_home = private_dir();
        let root = node_home
            .path()
            .canonicalize()
            .unwrap()
            .join(ROOT_DIRECTORY);
        let project = root.join(PROJECT_DIRECTORY);
        git_init(&project);
        let (parts, _guards) = node_parts(
            &store,
            served,
            vec![root],
            Vec::new(),
            NODE_NAME.parse::<NodeLabel>().ok(),
            false,
        )
        .unwrap()
        .unwrap();
        let claim = NodeClaim::take(&parts.state_dir).unwrap();
        let node = HeadlessNode::start(store, parts, claim, None).unwrap();
        let id = hub.until_linked();
        assign(&hub, &id);
        eventually(NEVER_LENT, || lent(&hub, &id).then_some(()));

        let mut acp = hub.acp(&runtime, &id);
        let created = acp.call(
            &runtime,
            NEW_SESSION,
            json!({ "cwd": project, "mcpServers": [] }),
        );
        let session = answer(&created)["sessionId"].clone();
        let prompted = acp.call(
            &runtime,
            PROMPT,
            json!({ "sessionId": session, "prompt": [{ "type": "text", "text": ASKED }] }),
        );
        let signed = heard.lock().unwrap().clone();
        node.stopper().cancel();
        let stopped = node.wait();
        hub.server.take().unwrap().stop().unwrap();

        assert_eq!(answer(&prompted)["stopReason"], END_TURN, "{prompted:?}");
        assert_eq!(chunks(&prompted, AGENT_CHUNK).concat(), ANSWERED);
        assert!(stopped.is_ok(), "{stopped:?}");
        let bearer = format!("{BEARER}{CANARY}");
        assert!(
            !signed.is_empty() && signed.iter().all(|authorization| *authorization == bearer),
            "{signed:?}"
        );
        let database = SessionDatabase::open_read_only(&storage).unwrap();
        assert!(
            database
                .local_session_locations()
                .unwrap()
                .iter()
                .any(|location| Value::String(location.id.to_string()) == session)
        );
        assert!(log::flush_blocking(LOG_FLUSH));
        let logged = fs::read_to_string(log::file_path(&log::tail_dir().unwrap(), 0)).unwrap();
        assert!(
            logged
                .lines()
                .any(|line| line.contains(TRACE_LINE) && line.contains(HELD_LEASE_TRACE)),
            "the log kept no trace line from the lease"
        );
        let home = PathBuf::from(env::var_os(HOME_ENV).unwrap());
        let files: Vec<(PathBuf, Vec<u8>)> = [home.as_path(), node_home.path()]
            .into_iter()
            .flat_map(files_under)
            .collect();
        let database_path = database.path().canonicalize().unwrap();
        assert!(
            files
                .iter()
                .any(|(path, _)| path.canonicalize().is_ok_and(|path| path == database_path))
        );
        for (path, bytes) in &files {
            assert!(
                !String::from_utf8_lossy(bytes).contains(CANARY),
                "the lent key is in {}",
                path.display()
            );
        }
        assert!(!logged.contains(CANARY), "the lent key was logged");
    });
}
