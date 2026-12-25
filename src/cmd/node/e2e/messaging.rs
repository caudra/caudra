//! `caudra node` with agent messaging: its link opens the mail channel its
//! sessions message the hub's own through, and the hub attests each sender's machine.

use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use caudra_agent::AgentMode;
use caudra_agent::peers::mail::MailActor;
use caudra_agent::peers::{
    PeerDescriptor, PeerHost, PeerSession, RequestIdentity, STATUS_QUEUED, SendReceipt,
};
use caudra_config::config_file::CONFIG_VERSION;
use caudra_config::{InboundPolicy, LinkConfig, global_config_path};
use caudra_serve::{
    Access, HeadlessNode, LinkStore, Messaging, NOT_A_SUBSCRIBE_TOKEN, NOT_THE_HUB, NodeClaim,
    NodeLabel, pair_hub,
};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::{PermissionMode, SessionDatabase};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{ALL_SPACES, NewSpace};
use clap::Parser;
use http::Method;
use serde_json::Value;

use super::{
    ANY_PORT, HUB_LABEL, Hub, ID_FIELD, INVITATIONS_PATH, MODEL_SPEC, NODE_NAME, NODES_PATH,
    eventually, isolated, node_parts, private_dir,
};
use crate::cli::{Cli, Command};
use crate::cmd::acp;
use crate::cmd::message::on_machine;
use crate::cmd::message::tokens::SHOWN_ONCE;
use crate::setup;
use crate::startup::Startup;

const LINK_CONFIG: &str = "[link]\nauto_local = false\n";
const LABEL_FIELD: &str = "label";
const SESSION_NAME: &str = "reviewer";
const TEXT: &str = "the nightly build failed";
const REQUEST: &str = "nightly-failure";
const NO_MESSAGING: &str = "the node started no messaging host";
const NEVER_LISTED: &str = "the hub never listed the other machine's session";
const NOT_A_MESSAGE_COMMAND: &str = "expected a message command";
const TOPIC: &str = "ci.failures";
const OTHER_TOPIC: &str = "ci.releases";
const SPACE: &str = "Release";
const GENERAL_NAME: &str = "General";
const SCOPES_FIELD: &str = "scopes";
const SPACE_FIELD: &str = "space";
const GROUP: &str = "build-fixes";
const SENDER_LABEL: &str = "nightly-ci";
const TEXT_FIELD: &str = "text";
const SENDER_FIELD: &str = "sender";
const NAME_FIELD: &str = "name";
const SECRET_FIELD: &str = "secret";
const TOKEN_FIELD: &str = "token";
const FILTER_FIELD: &str = "filter";
const KINDS_FIELD: &str = "kinds";
const KIND: &str = "commission_note";

fn register(host: &PeerHost, cwd: &Path) -> PeerSession {
    host.register(PeerDescriptor {
        session_id: SessionId::generate(),
        name: SESSION_NAME.to_owned(),
        cwd: cwd.to_owned(),
        mode: AgentMode::Build,
        permission_mode: PermissionMode::Ask,
        inbound: InboundPolicy::Auto,
        blocked: false,
        busy: false,
    })
    .unwrap()
}

/// Sends [`TEXT`] from `from` to `to` once the hub lists `to` to it.
fn send(from: &PeerSession, to: &PeerSession) -> SendReceipt {
    let target = eventually(NEVER_LISTED, || {
        smol::block_on(from.list())
            .ok()?
            .into_iter()
            .find(|peer| peer.session_id == to.session_id())
            .map(|peer| peer.target)
    });
    smol::block_on(from.send(
        &target,
        TEXT,
        None,
        RequestIdentity::Call(REQUEST.to_owned()),
    ))
    .unwrap()
}

/// The machine the message `session` takes next says its sender is on.
fn claimed_machine(session: &PeerSession) -> Option<String> {
    let claim = session.claim().unwrap();
    let machine = claim.messages()[0]
        .peer_event
        .as_ref()
        .and_then(|origin| origin.sender_machine.clone());
    claim.commit();
    machine
}

/// Runs `caudra message ARGS` on the machine whose state is `state`, answering
/// its exit code, stdout, and stderr.
pub(super) fn message(
    state: &StateDir,
    link: &LinkConfig,
    args: &[&str],
) -> (ExitCode, String, String) {
    let cli = Cli::try_parse_from(["caudra", "message"].iter().chain(args)).unwrap();
    let Some(Command::Message { action }) = cli.command else {
        panic!("{NOT_A_MESSAGE_COMMAND}");
    };
    let (mut out, mut warnings) = (Vec::new(), Vec::new());
    let code = on_machine(
        state,
        link,
        MailActor::Owner,
        action,
        &mut out,
        &mut warnings,
    )
    .unwrap();
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(warnings).unwrap(),
    )
}

fn json_lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn caudra_message_commands_reach_the_paired_hub_over_a_link_of_their_own() {
    isolated(|| {
        let hub_state_root = private_dir();
        let hub_state = StateDir::from_path(hub_state_root.path().canonicalize().unwrap());
        let hub = Hub::start(&hub_state, ANY_PORT);
        let node_root = private_dir();
        let node_state = StateDir::from_path(node_root.path().canonicalize().unwrap());
        let invitation = hub.json(Method::POST, INVITATIONS_PATH, None);
        pair_hub(
            &LinkStore::open(node_state.persistent_path()).unwrap(),
            invitation["urls"][0].as_str().unwrap(),
            Some(HUB_LABEL),
            true,
        )
        .unwrap();
        let link = LinkConfig::default();

        let (published, receipt, _) = message(
            &node_state,
            &link,
            &["publish", "--topic", TOPIC, "--from", SENDER_LABEL, TEXT],
        );
        let (created, _, _) = message(
            &node_state,
            &link,
            &["group", "create", GROUP, "--topic", TOPIC, "--json"],
        );
        let (_, logged, _) = message(&node_state, &link, &["log", "--topic", TOPIC, "--json"]);
        let (_, work, _) = message(&node_state, &link, &["work", "list", "--json"]);

        assert_eq!(published, ExitCode::SUCCESS, "{receipt}");
        assert_eq!(created, ExitCode::SUCCESS);
        let entries = json_lines(&logged);
        assert_eq!(entries.len(), 1, "{logged}");
        assert_eq!(entries[0][TEXT_FIELD], TEXT);
        assert_eq!(entries[0][SENDER_FIELD][NAME_FIELD], SENDER_LABEL);
        assert_eq!(work, "");
    });
}

#[test]
fn caudra_message_tokens_show_a_secret_once_on_the_hub_of_this_machine() {
    isolated(|| {
        let state_root = private_dir();
        let state = StateDir::from_path(state_root.path().canonicalize().unwrap());
        let _hub = Hub::start(&state, ANY_PORT);
        let link = LinkConfig::default();

        let (_, created, warned) = message(
            &state,
            &link,
            &[
                "tokens",
                "create",
                "--label",
                SENDER_LABEL,
                "--topic",
                TOPIC,
                "--json",
            ],
        );
        let (_, listed, _) = message(&state, &link, &["tokens", "list", "--json"]);
        let (_, shown, _) = message(&state, &link, &["tokens", "list"]);

        let created = &json_lines(&created)[0];
        let secret = created[SECRET_FIELD].as_str().unwrap();
        assert!(!secret.is_empty());
        assert!(warned.contains(SHOWN_ONCE), "{warned}");
        let tokens = json_lines(&listed);
        assert_eq!(tokens.len(), 1, "{listed}");
        assert_eq!(tokens[0][ID_FIELD], created[TOKEN_FIELD][ID_FIELD]);
        for listing in [&listed, &shown] {
            assert!(!listing.contains(secret), "{listing}");
        }
    });
}

#[test]
fn a_token_keeps_the_space_it_was_created_for() {
    isolated(|| {
        let state_root = private_dir();
        let state = StateDir::from_path(state_root.path().canonicalize().unwrap());
        let _hub = Hub::start(&state, ANY_PORT);
        let link = LinkConfig::default();
        let space = NewSpace {
            name: SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&state).unwrap();
        let space = database.spaces().create(space, SENDER_LABEL).unwrap().id;
        let token = |extra: &[&str]| {
            let create = ["tokens", "create", "--label", SENDER_LABEL, "--json"];
            let (_, created, _) = message(&state, &link, &[&create, extra].concat());
            json_lines(&created).remove(0)[TOKEN_FIELD].take()
        };

        let unnamed = token(&["--topic", TOPIC]);
        let general = token(&["--space", GENERAL_NAME, "--topic", TOPIC]);
        let sender = token(&["--space", SPACE, "--topic", TOPIC]);
        let subscriber = token(&["--space", SPACE, "--subscribe"]);
        let id = sender[ID_FIELD].as_str().unwrap();
        let change = ["tokens", "change", id, "--topic", OTHER_TOPIC, "--json"];
        let (_, changed, _) = message(&state, &link, &change);
        let (_, listed, _) = message(&state, &link, &["tokens", "list"]);

        for token in [&unnamed, &general] {
            assert_eq!(token[SCOPES_FIELD].get(SPACE_FIELD), None, "{token}");
        }
        for token in [&sender, &subscriber, &json_lines(&changed)[0]] {
            assert_eq!(token[SCOPES_FIELD][SPACE_FIELD], space.to_string());
        }
        for (token, shown) in [
            (unnamed, false),
            (general, false),
            (sender, true),
            (subscriber, true),
        ] {
            let id = token[ID_FIELD].as_str().unwrap();
            let line = listed.lines().find(|line| line.starts_with(id)).unwrap();
            assert_eq!(line.contains(&format!("in {SPACE}")), shown, "{line}");
        }
    });
}

#[test]
fn a_script_retry_with_a_key_sends_once() {
    isolated(|| {
        let state_root = private_dir();
        let state = StateDir::from_path(state_root.path().canonicalize().unwrap());
        let _hub = Hub::start(&state, ANY_PORT);
        let link = LinkConfig::default();
        let publish = || {
            message(
                &state,
                &link,
                &[
                    "publish",
                    "--topic",
                    TOPIC,
                    "--from",
                    SENDER_LABEL,
                    "--key",
                    REQUEST,
                    "--json",
                    TEXT,
                ],
            )
        };

        let (first, receipt, _) = publish();
        let (retried, replayed, _) = publish();
        let (_, logged, _) = message(&state, &link, &["log", "--topic", TOPIC, "--json"]);

        assert_eq!(first, ExitCode::SUCCESS, "{receipt}");
        assert_eq!(retried, ExitCode::SUCCESS, "{replayed}");
        assert_eq!(replayed, receipt);
        assert_eq!(json_lines(&logged).len(), 1, "{logged}");
    });
}

#[test]
fn caudra_message_subscriptions_belong_to_a_subscribe_token() {
    isolated(|| {
        let state_root = private_dir();
        let state = StateDir::from_path(state_root.path().canonicalize().unwrap());
        let _hub = Hub::start(&state, ANY_PORT);
        let link = LinkConfig::default();
        let token = |extra: &[&str]| {
            let args = [
                &["tokens", "create", "--label", SENDER_LABEL, "--json"],
                extra,
            ]
            .concat();
            let (_, created, _) = message(&state, &link, &args);
            json_lines(&created)[0][TOKEN_FIELD][ID_FIELD]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let subscriber = token(&["--subscribe"]);
        let sender = token(&["--topic", TOPIC]);

        let (_, created, _) = message(
            &state,
            &link,
            &[
                "subscriptions",
                "create",
                &subscriber,
                "--kind",
                KIND,
                "--topic",
                TOPIC,
                "--json",
            ],
        );
        let (_, listed, _) = message(&state, &link, &["subscriptions", "list", &subscriber]);
        let cli =
            Cli::try_parse_from(["caudra", "message", "subscriptions", "create", &sender]).unwrap();
        let Some(Command::Message { action }) = cli.command else {
            panic!("{NOT_A_MESSAGE_COMMAND}");
        };
        let refused = on_machine(
            &state,
            &link,
            MailActor::Owner,
            action,
            &mut Vec::new(),
            &mut Vec::new(),
        );

        let created = &json_lines(&created)[0];
        assert_eq!(created[FILTER_FIELD][KINDS_FIELD][0], KIND);
        let id = created[ID_FIELD].as_str().unwrap();
        assert!(listed.starts_with(id), "{listed}");
        assert!(listed.contains(TOPIC), "{listed}");
        assert_eq!(refused.unwrap_err().to_string(), NOT_A_SUBSCRIBE_TOKEN);
        let (_, removed, _) = message(&state, &link, &["subscriptions", "remove", &subscriber, id]);
        assert!(removed.contains(id), "{removed}");
    });
}

#[test]
fn caudra_message_tokens_need_the_server_of_this_machine() {
    let state_root = private_dir();
    let state = StateDir::from_path(state_root.path().canonicalize().unwrap());
    let cli = Cli::try_parse_from(["caudra", "message", "tokens", "list"]).unwrap();
    let Some(Command::Message { action }) = cli.command else {
        panic!("{NOT_A_MESSAGE_COMMAND}");
    };

    let refused = on_machine(
        &state,
        &LinkConfig::default(),
        MailActor::Owner,
        action,
        &mut Vec::new(),
        &mut Vec::new(),
    )
    .unwrap_err();

    assert_eq!(refused.to_string(), NOT_THE_HUB);
}

#[test]
fn a_node_mails_the_hubs_sessions_attested_as_its_machine() {
    isolated(|| {
        let hub_state_root = private_dir();
        let hub_state = StateDir::from_path(hub_state_root.path().canonicalize().unwrap());
        let hub_peers = private_dir();
        let cwd = hub_peers.path().canonicalize().unwrap();
        let hub_host = PeerHost::unlinked_in(cwd.clone(), Arc::default()).unwrap();
        let hub = Hub::serving(
            &hub_state,
            ANY_PORT,
            Access {
                messaging: Messaging {
                    host: Some(hub_host.clone()),
                    config: Default::default(),
                },
                ..Access::default()
            },
        );
        let config = global_config_path().unwrap();
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(
            &config,
            format!("version = {CONFIG_VERSION}\n{LINK_CONFIG}"),
        )
        .unwrap();
        let storage = StateDir::resolve().unwrap();
        let store = LinkStore::open(storage.persistent_path()).unwrap();
        let invitation = hub.json(Method::POST, INVITATIONS_PATH, None);
        pair_hub(
            &store,
            invitation["urls"][0].as_str().unwrap(),
            Some(HUB_LABEL),
            true,
        )
        .unwrap();
        let mut cli = Cli::try_parse_from(["caudra", "node"]).unwrap();
        cli.startup = Startup::load().unwrap();
        let served = acp::prepare(
            Some(MODEL_SPEC),
            &cli,
            storage,
            setup::MODE_NODE,
            Instant::now(),
        )
        .unwrap();
        let node_host = served.peer_host.as_deref().cloned().expect(NO_MESSAGING);
        let (parts, _guards) = node_parts(
            &store,
            served,
            vec![cwd.clone()],
            Vec::new(),
            NODE_NAME.parse::<NodeLabel>().ok(),
        )
        .unwrap()
        .unwrap();
        let claim = NodeClaim::take(&parts.state_dir).unwrap();
        let node = HeadlessNode::start(store, parts, claim, None).unwrap();
        let id = hub.until_linked();
        let on_hub = register(&hub_host, &cwd);
        let on_node = register(&node_host, &cwd);

        let sent = send(&on_node, &on_hub);
        let answered = send(&on_hub, &on_node);
        let nodes = hub.json(Method::GET, NODES_PATH, None);
        node.stopper().cancel();
        let stopped = node.wait();

        let label = nodes
            .as_array()
            .unwrap()
            .iter()
            .find(|listed| listed[ID_FIELD] == id.as_str())
            .and_then(|listed| listed[LABEL_FIELD].as_str())
            .map(str::to_owned);
        assert_eq!(
            [sent.status.as_str(), answered.status.as_str()],
            [STATUS_QUEUED; 2]
        );
        assert_eq!(claimed_machine(&on_hub), label);
        assert!(claimed_machine(&on_node).is_some());
        assert!(stopped.is_ok(), "{stopped:?}");
    });
}
