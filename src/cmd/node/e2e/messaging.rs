//! `caudra node` with cross-session messaging on: its link opens the mail channel its
//! sessions message the hub's own through, and the hub attests each sender's machine.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use caudra_agent::AgentMode;
use caudra_agent::peers::{
    HELD_REMOTE, PeerDescriptor, PeerHost, PeerSession, STATUS_HELD, SendReceipt,
};
use caudra_config::config_file::CONFIG_VERSION;
use caudra_config::{InboundPolicy, global_config_path};
use caudra_serve::{Access, HeadlessNode, LinkStore, Messaging, NodeLabel, pair_hub};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::sessions::PermissionMode;
use clap::Parser;
use isahc::http::Method;

use super::{
    ANY_PORT, HUB_LABEL, Hub, ID_FIELD, INVITATIONS_PATH, MODEL_SPEC, NODE_NAME, NODES_PATH,
    eventually, isolated, node_parts, private_dir,
};
use crate::cli::Cli;
use crate::cmd::acp;
use crate::setup;
use crate::startup::Startup;

const MESSAGING_CONFIG: &str =
    "[experimental]\nserve = true\ncross_session_messaging = true\n[link]\nauto_local = false\n";
const LABEL_FIELD: &str = "label";
const SESSION_NAME: &str = "reviewer";
const TEXT: &str = "the nightly build failed";
const REQUEST: &str = "nightly-failure";
const NO_MESSAGING: &str = "the node started no messaging host";
const NEVER_LISTED: &str = "the hub never listed the other machine's session";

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
    smol::block_on(from.send(&target, TEXT, None, REQUEST)).unwrap()
}

/// Why `session` holds each message, and the machine it says its sender is on.
fn held(session: &PeerSession) -> Vec<(String, Option<String>)> {
    session
        .inbox_snapshot()
        .unwrap()
        .messages
        .into_iter()
        .map(|held| (held.reason, held.sender_machine))
        .collect()
}

#[test]
fn a_node_with_messaging_on_mails_the_hubs_sessions_attested_as_its_machine() {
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
                messaging: Some(Messaging {
                    host: Some(hub_host.clone()),
                    config: Default::default(),
                }),
                ..Access::default()
            },
        );
        let config = global_config_path().unwrap();
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(
            &config,
            format!("version = {CONFIG_VERSION}\n{MESSAGING_CONFIG}"),
        )
        .unwrap();
        let storage = StateDir::resolve().unwrap();
        let store = LinkStore::open(storage.persistent_path()).unwrap();
        let invitation = hub.json(Method::POST, INVITATIONS_PATH, None);
        pair_hub(
            &store,
            invitation["urls"][0].as_str().unwrap(),
            Some(HUB_LABEL),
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
            served,
            vec![cwd.clone()],
            Vec::new(),
            NODE_NAME.parse::<NodeLabel>().ok(),
        )
        .unwrap();
        let node = HeadlessNode::start(store, parts).unwrap();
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
            [STATUS_HELD; 2]
        );
        assert_eq!(held(&on_hub), [(HELD_REMOTE.to_owned(), label)]);
        let from_hub = held(&on_node);
        assert_eq!(from_hub.len(), 1);
        assert_eq!(from_hub[0].0, HELD_REMOTE);
        assert!(from_hub[0].1.is_some(), "{from_hub:?}");
        assert!(stopped.is_ok(), "{stopped:?}");
    });
}
