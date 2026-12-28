//! Persistent agents through the hub: the owner's `/api/agents`, and the
//! wake that opens an agent's conversation on the node it is pinned to when
//! mail waits for it, delivering through the conversation's inbox, and the
//! owner's `/api/inbox` of the mail waiting on them.

use std::collections::HashSet;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::{fs, slice, thread};

use caudra_agent::AgentMode;
use caudra_agent::apps::{release, shared};
use caudra_agent::cancel::CancelToken;
use caudra_agent::native::WirePeerDecision;
use caudra_agent::peers::commission::GuidanceFrom;
use caudra_agent::peers::hub::{
    LIMITS_UNREAD, MAIL_RETENTION, MailStore, NODE_UNLINKED, RECIPIENT_BLOCKED, SqliteMailStore,
    WorkReview,
};
use caudra_agent::peers::setup::{HubReach, SetupReport};
use caudra_agent::peers::{
    HELD_SCREENED_WORK, PeerAgent, PeerDescriptor, PeerHost, PeerSession, RequestIdentity,
    STATUS_HELD, STATUS_UNAVAILABLE, handle_address, history_retention,
};
use caudra_agent::projects;
use caudra_agent::spaces::owner::{self, Edit};
use caudra_agent::spaces::{EnterError, reenter};
use caudra_config::config_file::CONFIG_FILE;
use caudra_config::spaces::SpaceContext;
use caudra_config::{InboundPolicy, LinkService, MessagingConfig};
use caudra_link::control::ProcessKind;
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentDefinition, AgentRegistry, Lifecycle, NewAgent, WakeLimits};
use caudra_storage::chains::DAY_MS;
use caudra_storage::id::{AgentId, CommissionId, SessionId, SessionRef, SpaceId};
use caudra_storage::mail_journal::{MailJournal, WokenAgent};
use caudra_storage::messages::{
    Approval, CommissionState, GroupPolicy, MAX_GUIDANCE_BYTES, MessageAudience, MessageLog,
    MessageSender, NewMessage, REQUEST_EXPIRED, REQUEST_UNDELIVERED, WorkState, Worker,
};
use caudra_storage::project_identity::ProjectId;
use caudra_storage::project_registry::DecidedBy;
use caudra_storage::sessions::{OpenSession, PermissionMode, Session, SessionDatabase};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{
    ALL_SPACES, Access as ItemAccess, GENERAL, ItemKind as SpaceItem, SpaceError, SpaceSpend,
    scoped,
};
use caudra_terminal_host::status::{BlockKind, PaneState};
use futures_lite::future::{self, block_on};
use futures_lite::io::{AsyncBufReadExt, AsyncWriteExt};
use http::{Method, StatusCode};
use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::{test_case, test_matrix};

use super::headless::{StopOnDrop, parts, run_claimed, state_dir};
use super::hub_provider_accounts::manage;
use super::mail::{Machine, REQUEST, TEXT, listed, listing, messaging, routing_mail};
use super::spaces::{
    BLOCKED_FIELD, NEVER_APPLIED, NEVER_SYNCED, SPACES_FIELD, database, hide_spaces, project,
};
use super::{
    HUB_LABEL, INSTANCES_FIELD, Linked, MODEL, PAUSED_FIELD, POLICY_FIELD, Rig, Showing,
    StatusStream, StoredMessage, TestNode, eventually, now_ms,
};
use crate::access::{Refusal, Scope};
use crate::agents::{
    AGENT_PATH, AGENTS_PATH, ALIAS_RETIRED, AgentView, CreateAgent, EditAgent,
    MESSAGING_STATUS_PATH, PAUSE_PATH, RECLAIM_MISMATCH, RESUME_PATH, REVISION_CONFLICT,
    ReclaimAlias, SPACE_REFUSED,
};
use crate::commissions::{
    APPROVE_PATH, COMMISSION_NOT_FOUND, COMMISSION_PATH, COMMISSIONS_PATH, CommissionList,
    CommissionView, DISMISS_PATH, Decision, GUIDE_PATH, Guidance, Guided, REASON_REQUIRED,
    REJECT_PATH, TEXT_REQUIRED, TOO_LARGE, WRONG_STATE, WatchPlace,
};
use crate::events::{Activity, INBOX_EVENT};
use crate::inbox::{
    BudgetItem, DECISION_PATH, DecisionRequest, INBOX_PATH, INBOX_SUMMARY_PATH, ITEM_NOT_FOUND,
    InboxItem, InboxList, ItemKind, MAX_PAUSED_WORK, PUT_OFF_PATH, REVIEW_PATH, ReviewReply,
    STALE_REVIEW, Unlisted, WORK_REVIEW_PATH, WorkReviewReply, WorkReviewRequest,
};
use crate::link::mail::attach_mail;
use crate::link::routing::CONTROL_PAUSED;
use crate::link::wake::{HOST_REFUSED, NO_AGENT_HOST, NODE_REVOKED, NODE_STOPPED, settle};
use crate::link::{LinkStore, LiveNodePolicy, NodeParts, manage_hub, node_path, pair_hub};
use crate::mail_ingress::UNAVAILABLE;
use crate::mail_tokens::{
    MailPause, PAUSE_PATH as MAIL_PAUSE_PATH, RESUME_PATH as MAIL_RESUME_PATH,
};
use crate::node_instance::NodeClaim;
use crate::spaces::UNKNOWN_SPACE_KIND;
use crate::test_server::{Reply, TestServer, private_dir, set_budget};
use crate::workbench::page::encoded;
use crate::{
    Access, AcpConnector, AcpInput, AcpOutput, AcpStopError, HostClaim, HostSessions, IdleClose,
};

const ALIAS: &str = "peer_deployer";
const OTHER_ALIAS: &str = "peer_reviewer";
const SESSION_NAME: &str = "agent";
const INITIALIZE: &str = "initialize";
const AGENT_OPEN: &str = "_caudra/agent/open";
const MAIL_CONTROLLER: &str = "mail:";
const REASON_FIELD: &str = "reason";
const SCOPES_FIELD: &str = "scopes";
const SPACE_NAME: &str = "Caudra";
const CHANGED_MODEL: &str = "anthropic/claude-test";
const LIMITED_TOOL: &str = "websearch";
const NEVER_WOKEN: &str = "the hub never woke the agent";
const NEVER_DELIVERED: &str = "the woken agent's inbox never got the mail";
const NEVER_NOTED: &str = "the hub never noted why the agent did not wake";
const NEVER_LINKED: &str = "the sender never reached the hub";
const STILL_HELD: &str = "the hub still lists the stopped conversation";
const NEVER_FOLLOWED: &str = "the agent never followed its conversation to another space";
const NEVER_PAUSED: &str = "the hub never saw the node pause remote control";
const NEVER_LISTED_HELD: &str = "the inbox never listed the held mail";
const NEVER_DECIDED: &str = "the holder never took the decision";
const ROW_PLACEHOLDER: &str = "{row}";
const STALE_REVISION: &str = "0000000000000000";
const VERSION_FIELD: &str = "version";
const BUILD_MODE: &str = "build";
const AUTO_INBOUND: &str = "auto";
const ASK_CEILING: &str = "ask";
const ID_PLACEHOLDER: &str = "{id}";
const RETIRE_SUFFIX: &str = "/retire";
const RECLAIM_SUFFIX: &str = "/reclaim";
const PROTOCOL_VERSION: u64 = 1;
const INVALID_PARAMS: i64 = -32602;
const WAKES_PER_HOUR: NonZeroU32 = NonZeroU32::new(60).unwrap();
const REQUESTER_ALIAS: &str = "peer_planner";
const COMMISSION_KEY: &str = "nightly-fix";
const HOLD_INBOUND: &str = "hold";
const REFUSE_INBOUND: &str = "refuse";
const REJECTION: &str = "Not this week";
const DECLINE_REASON: &str = "Out of scope for this agent";
const UNKNOWN_COMMISSION: &str = "com_01m74j70wseejvse8rx38arjz7";
const NEVER_CLAIMED: &str = "the requester never received the outcome";
const GUIDANCE_TEXT: &str = "Deploy to staging first";
const WORK_GROUP: &str = "ci-triage";
const WORK_TOPIC: &str = "ci.failures";
const WORK_PUBLISHER: &str = "ci-bot";
const WORK_MEMBER: &str = "member-session";
const WORK_PLACEHOLDER: &str = "{work}";
const UNKNOWN_WORK: &str = "work-unknown";
const NEVER_LISTED_WORK: &str = "the inbox never listed the paused work";
const NEVER_LISTED_APPROVAL: &str = "the inbox never listed the blocked conversation";
const NO_LOCATOR: &str = "a claimed commission must show where it runs";
const TOKEN_KEY: &str = "\"token\"";
const SPACE: &str = "Release";
const OTHER_SPACE: &str = "Client";
const SPACE_PLACEHOLDER: &str = "{space}";
const DOLLAR: f64 = 1.0;
const DOLLAR_SPENT: &str = "The space \"Release\" has spent its budget of $1 a day";
const SPACE_PAUSED: &str = "The space \"Release\" is paused";
const NEVER_FAILED: &str = "the commission never failed though its request is lost";
const TESTER: &str = "tester";
const APPS_DIR: &str = "apps";

/// Stands in for a node's ACP host as the hub's agent host reaches it: each
/// open registers the agent's conversation as a messaging session of the
/// node, which it keeps until stopped, and is never prompted.
struct AgentHost {
    peers: PeerHost,
    /// Where it stores the conversations, if it does.
    state: Option<StateDir>,
    /// What happens once the hub bound a conversation and before it opens here.
    meanwhile: OnceLock<Box<dyn Fn() + Send + Sync>>,
    opened: Arc<Mutex<Opened>>,
}

#[derive(Default)]
struct Opened {
    /// The params of each open, and the controller of its connection.
    opens: Vec<(Value, String)>,
    sessions: Vec<PeerSession>,
}

impl AgentHost {
    fn new(peers: PeerHost) -> Arc<Self> {
        Self::storing(peers, None)
    }

    fn storing(peers: PeerHost, state: Option<StateDir>) -> Arc<Self> {
        Arc::new(Self {
            peers,
            state,
            meanwhile: OnceLock::new(),
            opened: Arc::default(),
        })
    }

    fn opened(&self) -> MutexGuard<'_, Opened> {
        self.opened.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn opens(&self) -> Vec<(Value, String)> {
        self.opened().opens.clone()
    }

    /// The conversation the last open registered, once one did.
    fn session(&self) -> PeerSession {
        eventually(NEVER_WOKEN, || !self.opened().sessions.is_empty());
        self.opened().sessions.last().unwrap().clone()
    }

    /// How much mail the last conversation holds for its owner's review.
    fn held(&self) -> usize {
        let opened = self.opened();
        opened.sessions.last().map_or(0, |last| last.held().len())
    }

    /// Ends every conversation, as a host restart does.
    fn stop_conversations(&self) {
        self.opened().sessions.clear();
    }
}

impl HostSessions for AgentHost {
    fn open_sessions(&self) -> Option<Vec<OpenSession>> {
        Some(Vec::new())
    }

    fn claim(&self, _: &Path) -> Option<HostClaim> {
        Some(HostClaim::new(|_, _| IdleClose::Closed))
    }
}

impl AcpConnector for AgentHost {
    fn connect(&self, _: AcpInput, _: AcpOutput, _: usize, _: Option<String>) -> Option<u64> {
        None
    }

    fn connect_agent(
        &self,
        mut input: AcpInput,
        mut output: AcpOutput,
        _: usize,
        controller: String,
    ) -> Option<u64> {
        if let Some(meanwhile) = self.meanwhile.get() {
            meanwhile();
        }
        let (peers, state) = (self.peers.clone(), self.state.clone());
        let opened = Arc::clone(&self.opened);
        thread::spawn(move || {
            future::block_on(async {
                let mut line = String::new();
                while input.read_line(&mut line).await.is_ok_and(|read| read > 0) {
                    let request: Value = serde_json::from_str(&line).unwrap();
                    line.clear();
                    let result = match request["method"].as_str() {
                        Some(INITIALIZE) => Ok(
                            json!({ "protocolVersion": PROTOCOL_VERSION, "agentCapabilities": {} }),
                        ),
                        Some(AGENT_OPEN) => {
                            let params = &request["params"];
                            open(&peers, state.as_ref(), &opened, params, &controller)
                        }
                        _ => continue,
                    };
                    let mut answer = json!({ "jsonrpc": "2.0", "id": request["id"] });
                    match result {
                        Ok(result) => answer["result"] = result,
                        Err(refused) => {
                            answer["error"] =
                                json!({ "code": INVALID_PARAMS, "message": refused.to_string() });
                        }
                    }
                    if output
                        .write_all(format!("{answer}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            });
        });
        Some(1)
    }

    fn shutdown(&self) -> Result<(), AcpStopError> {
        Ok(())
    }
}

/// Saves the conversation `session` in `space`.
fn save(database: &mut SessionDatabase, session: SessionId, space: SpaceId, cwd: &str) {
    let mut new = Session::<StoredMessage, Value, Value>::new(MODEL, cwd);
    new.id = session;
    new.set_space(Some(space));
    database.save(&new, None).unwrap();
}

/// The space of the conversation `session` in `state`, which stores it for
/// `agent` first as `params` ask when it is new, or why it refuses.
fn stored(
    state: &StateDir,
    session: SessionId,
    agent: &AgentId,
    params: &Value,
) -> Result<SpaceContext, EnterError> {
    let asked = serde_json::from_value(params["space"].clone()).unwrap_or(GENERAL);
    let cwd = params["revision"]["cwd"].as_str().unwrap();
    let entered = reenter(state, session, Some(asked), cwd.as_ref())?;
    let space = entered.held().space();
    let mut database = SessionDatabase::open_state(state).unwrap();
    if database.spaces().session_space(session).unwrap().is_none() {
        save(&mut database, session, space, cwd);
    }
    let woken = WokenAgent {
        id: agent,
        generation: params["generation"].as_u64().unwrap(),
        name: ALIAS,
        space,
        limits: &Limits::default(),
    };
    MailJournal::open(state)
        .and_then(|mut journal| journal.bind_session(&woken, &session, now_ms()))
        .unwrap();
    Ok(entered)
}

/// Registers the conversation `params` names as the agent it runs as, unless
/// it runs already.
fn open(
    peers: &PeerHost,
    state: Option<&StateDir>,
    opened: &Mutex<Opened>,
    params: &Value,
    controller: &str,
) -> Result<Value, EnterError> {
    let conversation: SessionRef = params["conversationId"].as_str().unwrap().parse().unwrap();
    let agent: AgentId = params["agentId"].as_str().unwrap().parse().unwrap();
    let space = match state {
        Some(state) => stored(state, conversation.id(), &agent, params)?,
        None => SpaceContext::detached(),
    };
    let descriptor = PeerDescriptor {
        session_id: conversation.id(),
        name: SESSION_NAME.to_owned(),
        cwd: PathBuf::from(params["revision"]["cwd"].as_str().unwrap()),
        mode: AgentMode::Build,
        permission_mode: PermissionMode::Ask,
        inbound: InboundPolicy::Auto,
        blocked: false,
        busy: false,
    };
    let peer = PeerAgent {
        id: agent,
        alias: params["alias"].as_str().map(str::to_owned),
        inbound: serde_json::from_value(params["revision"]["inboundPolicy"].clone()).ok(),
    };
    let opened = || opened.lock().unwrap_or_else(PoisonError::into_inner);
    let runs = |session: &PeerSession| session.session_id() == conversation.id();
    let resumed = opened().sessions.iter().any(runs);
    let session = (!resumed).then(|| {
        let config = MessagingConfig::default();
        let session = peers
            .register_in(descriptor, &config, None, Some(&peer), None, space)
            .unwrap();
        session.claim_handle().unwrap();
        session
    });
    let mut opened = opened();
    opened.opens.push((params.clone(), controller.to_owned()));
    opened.sessions.extend(session);
    Ok(json!({
        "sessionId": conversation.to_string(),
        "generation": params["generation"],
        "resumed": resumed,
    }))
}

/// A machine paired with the hub whose `caudra node` processes run
/// [`AgentHost`]s, serving its peers directory.
struct AgentMachine {
    id: String,
    state: TempDir,
    peers_dir: TempDir,
    peers: PeerHost,
}

impl AgentMachine {
    fn paired(rig: &Rig) -> Self {
        let state = private_dir();
        let store = LinkStore::open(state.path()).unwrap();
        pair_hub(&store, &rig.invite(), Some(HUB_LABEL), true).unwrap();
        let peers_dir = private_dir();
        let peers = PeerHost::unlinked_in(peers_dir.path().canonicalize().unwrap(), Arc::default())
            .unwrap();
        Self {
            id: store.identity().public().node_id().to_string(),
            state,
            peers_dir,
            peers,
        }
    }

    fn cwd(&self) -> PathBuf {
        self.peers_dir.path().canonicalize().unwrap()
    }

    /// Starts a `caudra node` process serving `host`, with this machine's messaging.
    fn start(&self, host: &Arc<AgentHost>) -> StopOnDrop {
        self.started(host).0
    }

    /// [`Self::start`], with the process's live policy.
    fn started(&self, host: &Arc<AgentHost>) -> (StopOnDrop, LiveNodePolicy) {
        self.started_claiming(host, &state_dir(&self.state))
    }

    /// [`Self::started`] with the node's claim on `claimed`, so a second
    /// process of this machine's key runs beside the first, as one on a copy
    /// of its state directory would.
    fn started_claiming(
        &self,
        host: &Arc<AgentHost>,
        claimed: &StateDir,
    ) -> (StopOnDrop, LiveNodePolicy) {
        let parts = parts(
            &state_dir(&self.state),
            &self.cwd(),
            LinkService::ALL.into(),
            false,
        );
        let policy = parts.policy.clone();
        let (stop, _, _) = run_claimed(
            LinkStore::open(self.state.path()).unwrap(),
            NodeParts {
                acp: Arc::clone(host) as Arc<dyn AcpConnector>,
                peer_host: Some(self.peers.clone()),
                ..parts
            },
            NodeClaim::take(claimed).unwrap(),
        );
        (stop, policy)
    }

    fn definition(&self) -> AgentDefinition {
        definition(&self.cwd())
    }

    /// A persistent agent pinned to this machine, answering to `alias`.
    fn agent(&self, rig: &Rig, alias: Option<&str>) -> AgentView {
        create(rig, alias, Some(self.id.clone()), self.definition())
    }

    /// [`Self::agent`], holding every message for the owner's review.
    fn holding_agent(&self, rig: &Rig, alias: Option<&str>) -> AgentView {
        create(rig, alias, Some(self.id.clone()), holding(&self.cwd()))
    }
}

fn definition(cwd: &Path) -> AgentDefinition {
    AgentDefinition {
        cwd: cwd.to_string_lossy().into_owned(),
        model: None,
        profile: None,
        mode: BUILD_MODE.to_owned(),
        inbound_policy: AUTO_INBOUND.to_owned(),
        permission_ceiling: ASK_CEILING.to_owned(),
        enabled: true,
        wake: WakeLimits {
            max_concurrent: NonZeroU32::MIN,
            per_hour: WAKES_PER_HOUR,
        },
        budget: None,
        limits: Default::default(),
        subscriptions: Default::default(),
    }
}

fn holding(cwd: &Path) -> AgentDefinition {
    AgentDefinition {
        inbound_policy: HOLD_INBOUND.to_owned(),
        ..definition(cwd)
    }
}

/// A persistent agent pinned to `node`, the hub's own when `None`.
fn create(
    rig: &Rig,
    alias: Option<&str>,
    node: Option<String>,
    definition: AgentDefinition,
) -> AgentView {
    create_in(rig, None, alias, node, definition)
}

fn create_in(
    rig: &Rig,
    space: Option<SpaceId>,
    alias: Option<&str>,
    node: Option<String>,
    definition: AgentDefinition,
) -> AgentView {
    let reply = ask_for(rig, space, alias, node, definition);
    assert_eq!(reply.status, StatusCode::CREATED, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

fn ask_for(
    rig: &Rig,
    space: Option<SpaceId>,
    alias: Option<&str>,
    node: Option<String>,
    definition: AgentDefinition,
) -> Reply {
    let request = CreateAgent {
        space,
        alias: alias.map(str::to_owned),
        node,
        definition,
    };
    rig.send(
        Method::POST,
        AGENTS_PATH,
        Some(serde_json::to_value(request).unwrap()),
    )
}

/// A space of the hub besides General.
fn new_space(rig: &Rig, name: &str) -> SpaceId {
    let database = SessionDatabase::open_state(&rig.hub.state_dir).unwrap();
    database.spaces().made(name)
}

/// Moves `project` to `space` as the owner of the hub does.
fn move_project(rig: &Rig, project: ProjectId, space: SpaceId) {
    let state = &rig.hub.state_dir;
    let expected = database(state.persistent_path())
        .spaces()
        .revision()
        .unwrap();
    let edit = Edit::Hold {
        space,
        items: vec![(SpaceItem::Project, project.to_string())],
        access: Some(ItemAccess::Home),
    };
    let config = state.persistent_path().join(CONFIG_FILE);
    owner::edit(state, &config, expected, edit, TESTER, true).unwrap();
}

/// An agent of the space `SPACE` that sessions in General may write to, with
/// the name they reach it by. The host of its node, the hub's own, opens none.
fn shared_agent(rig: &Rig) -> (AgentId, String) {
    let space = new_space(rig, SPACE);
    let definition = definition(rig.hub.state_dir.persistent_path());
    let agent = create_in(rig, Some(space), Some(ALIAS), None, definition)
        .agent
        .id;
    let database = SessionDatabase::open_state(&rig.hub.state_dir).unwrap();
    let access = Some(ItemAccess::Use);
    (database.spaces())
        .share(
            SpaceItem::Agent,
            &agent.to_string(),
            GENERAL,
            access,
            TESTER,
        )
        .unwrap();
    (agent, format!("{ALIAS}#{agent}"))
}

/// `name` in the space `space` as the owner writes it.
fn named(space: &str, name: &str) -> String {
    format!("{space}/{name}")
}

/// Sends `TEXT` to `alias` from a session on another linked machine.
fn mail(sender: &Machine, alias: &str) {
    let from = sender.register(None);
    eventually(NEVER_LINKED, || block_on(from.list()).is_ok());
    block_on(from.send_named(
        &handle_address(alias),
        TEXT,
        None,
        false,
        RequestIdentity::Call(REQUEST.into()),
    ))
    .unwrap();
}

/// Why the hub last could not offer the mail queued for `agent`, once it noted why.
fn noted(rig: &Rig, agent: &AgentId, wanted: &str) {
    eventually(NEVER_NOTED, || {
        SqliteMailStore::open(&rig.hub.state_dir)
            .ok()
            .and_then(|mut store| store.queued(agent).ok())
            .is_some_and(|rows| {
                rows.iter()
                    .any(|row| row.problem.as_deref() == Some(wanted))
            })
    });
}

fn reason(reply: &Reply) -> String {
    let body: Value = serde_json::from_str(&reply.body).unwrap();
    body[REASON_FIELD].as_str().unwrap().to_owned()
}

fn at(template: &str, agent: &str) -> String {
    template.replace(ID_PLACEHOLDER, agent)
}

fn at_row(template: &str, row: i64) -> String {
    template.replace(ROW_PLACEHOLDER, &row.to_string())
}

fn listed_inbox(rig: &Rig) -> InboxList {
    let reply = rig.send(Method::GET, INBOX_PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

fn inbox_summary(rig: &Rig) -> Value {
    let reply = rig.send(Method::GET, INBOX_SUMMARY_PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

fn totals(held: usize, commission: usize, commission_failed: usize, work_review: usize) -> Value {
    json!({
        "held": held, "commission": commission, "commission_failed": commission_failed,
        "work_review": work_review, "budget": 0, "approvals": []
    })
}

/// The held mail the inbox lists, once it does.
fn held_item(rig: &Rig) -> InboxItem {
    let mut held = None;
    eventually(NEVER_LISTED_HELD, || {
        held = listed_inbox(rig)
            .items
            .into_iter()
            .find(|item| item.kind == ItemKind::Held);
        held.is_some()
    });
    held.unwrap()
}

/// Approves row `row` under the review `token` and `revision` name.
fn decide(rig: &Rig, row: i64, token: u64, revision: &str) -> Reply {
    let request = DecisionRequest {
        decision: WirePeerDecision::Approve,
        token,
        revision: revision.to_owned(),
    };
    rig.send(
        Method::POST,
        &at_row(DECISION_PATH, row),
        Some(serde_json::to_value(request).unwrap()),
    )
}

/// The first inbox version `stream` tells from here on that is at least `least`.
fn inbox_version(stream: &mut StatusStream, rig: &Rig, least: u64) -> u64 {
    let told = stream.until(rig, |name, told| {
        name == INBOX_EVENT
            && told[VERSION_FIELD]
                .as_u64()
                .is_some_and(|version| version >= least)
    });
    told[VERSION_FIELD].as_u64().unwrap()
}

#[test]
fn mail_wakes_an_agent_on_its_node_into_its_inbox() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let _node = machine.start(&host);
    rig.until_online(&machine.id, true);
    let limits = json!({ "tools": { "except": [LIMITED_TOOL] } });
    let limited = AgentDefinition {
        limits: serde_json::from_value(limits.clone()).unwrap(),
        ..machine.definition()
    };
    let agent = create(&rig, Some(ALIAS), Some(machine.id.clone()), limited);
    let sender = Machine::linked(&rig);

    mail(&sender, ALIAS);

    let woken = host.session();
    eventually(NEVER_DELIVERED, || woken.has_pending());
    let (params, controller) = host.opens().pop().unwrap();
    assert_eq!(params["revision"]["limits"], limits);
    assert!(controller.starts_with(MAIL_CONTROLLER), "{controller}");
    assert_eq!(params["agentId"], agent.agent.id.to_string());
    assert_eq!(params["alias"], ALIAS);
    let bound = AgentRegistry::open(&rig.hub.state_dir)
        .unwrap()
        .conversation(&agent.agent.id)
        .unwrap()
        .unwrap();
    assert_eq!(params["conversationId"], bound.session.to_string());
    assert_eq!(params["generation"], bound.generation);
}

#[test]
fn a_conversation_woken_again_after_it_stopped_is_the_same_one() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let _node = machine.start(&host);
    rig.until_online(&machine.id, true);
    machine.agent(&rig, Some(ALIAS));
    let sender = Machine::linked(&rig);
    let watcher = sender.register(None);
    mail(&sender, ALIAS);
    let first = host.session();
    eventually(NEVER_DELIVERED, || first.has_pending());
    let stopped = first.session_id();
    drop(first);
    host.stop_conversations();
    eventually(STILL_HELD, || listing(&watcher, stopped).is_none());

    mail(&sender, ALIAS);

    eventually(NEVER_WOKEN, || host.opens().len() == 2);
    eventually(NEVER_DELIVERED, || host.session().has_pending());
    let opens: Vec<Value> = host.opens().into_iter().map(|(params, _)| params).collect();
    assert_eq!(opens[0]["conversationId"], opens[1]["conversationId"]);
    assert_eq!(
        [&opens[0]["generation"], &opens[1]["generation"]],
        [&json!(1), &json!(2)]
    );
}

/// A machine that its hub manages and that told it of a folder with a project,
/// which it opens agents in.
struct AgentFolder {
    linked: Linked,
    hub: SessionDatabase,
    host: Arc<AgentHost>,
    project: ProjectId,
    cwd: PathBuf,
    _peers_dir: TempDir,
}

impl AgentFolder {
    fn synced() -> Self {
        let rig = routing_mail(None);
        let peers_dir = private_dir();
        let peers = PeerHost::unlinked_in(peers_dir.path().canonicalize().unwrap(), Arc::default())
            .unwrap();
        let mut host = None;
        let node = TestNode::local_altered(None, Arc::default(), ProcessKind::Headless, |state| {
            let storing = AgentHost::storing(peers.clone(), Some(state.state_dir.clone()));
            state.host = Arc::clone(&storing) as Arc<dyn AcpConnector>;
            host = Some(storing);
        });
        let cwd = node.root().join(SESSION_NAME);
        fs::create_dir(&cwd).unwrap();
        let project = project(&database(node.root()));
        let machine = StateDir::from_path(node.root().to_owned());
        projects::bind(&machine, &cwd, project, DecidedBy::Operator).unwrap();
        let linked = Linked::around(rig, node.with_store());
        manage(&linked.rig, &linked.node, &linked.open);
        let runtime = &linked.node.runtime;
        let attaching = attach_mail(&linked.open.link, &peers, SESSION_NAME.into(), None);
        runtime.spawn(runtime.block_on(attaching).unwrap());
        let hub = database(linked.rig.hub.state_dir.persistent_path());
        eventually(NEVER_SYNCED, || {
            let folders = hub.project_registry().node_bindings(Some(&linked.id));
            !folders.unwrap().is_empty()
        });
        Self {
            linked,
            hub,
            host: host.unwrap(),
            project,
            cwd,
            _peers_dir: peers_dir,
        }
    }

    /// Moves the project to a new space of the hub.
    fn moved(&self) -> SpaceId {
        let rig = &self.linked.rig;
        let space = new_space(rig, SPACE);
        move_project(rig, self.project, space);
        space
    }
}

#[test_case(Path::to_owned, true ; "in_the_folder")]
#[test_case(|folder| folder.join(APPS_DIR), true ; "below_the_folder")]
#[test_case(|folder| folder.parent().unwrap().to_owned(), false ; "elsewhere")]
fn a_new_agent_on_a_linked_machine_works_in_the_space_of_its_folder(
    cwd: fn(&Path) -> PathBuf,
    follows: bool,
) {
    let folder = AgentFolder::synced();
    let space = folder.moved();

    let Linked { rig, id, .. } = &folder.linked;
    let agent = create(rig, None, Some(id.clone()), definition(&cwd(&folder.cwd)));

    assert_eq!(agent.space, if follows { space } else { GENERAL });
}

#[test]
fn an_agent_on_a_linked_machine_works_in_the_space_it_was_created_in() {
    let folder = AgentFolder::synced();
    let Linked { rig, node, id, .. } = &folder.linked;
    let space = new_space(rig, SPACE);
    let outside = folder.cwd.parent().unwrap();

    let created = create_in(
        rig,
        Some(space),
        Some(ALIAS),
        Some(id.clone()),
        definition(outside),
    );

    assert_eq!(created.space, space);
    let agent = created.agent.id.to_string();
    let access = Some(ItemAccess::Use);
    folder
        .hub
        .spaces()
        .share(SpaceItem::Agent, &agent, GENERAL, access, TESTER)
        .unwrap();
    mail(&Machine::linked(rig), &format!("{ALIAS}#{agent}"));
    let session = folder.host.session();
    eventually(NEVER_DELIVERED, || session.has_pending());
    let machine = database(node.root());
    let works_in = machine.spaces().session_space(session.session_id());
    assert_eq!(works_in.unwrap(), Some(space));
}

#[test_case(SpaceId::generate() ; "nobody_knows")]
#[test_case(ALL_SPACES ; "that_only_holds_limits")]
fn no_agent_is_created_in_a_space(space: SpaceId) {
    let rig = routing_mail(None);
    let definition = definition(rig.hub.state_dir.persistent_path());

    let refused = ask_for(&rig, Some(space), Some(ALIAS), None, definition);

    assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
    assert_eq!(reason(&refused), UNKNOWN_SPACE_KIND);
    let agents = rig.send(Method::GET, AGENTS_PATH, None);
    assert_eq!(
        serde_json::from_str::<Value>(&agents.body).unwrap(),
        json!([])
    );
}

/// The hub gave it a conversation before it asked the machine.
#[test]
fn an_agent_that_its_machine_refused_moves_to_the_space_of_its_folder() {
    let folder = AgentFolder::synced();
    let Linked { rig, node, id, .. } = &folder.linked;
    let space = folder.moved();
    let machine = StateDir::from_path(node.root().to_owned());
    let mut refused = None;
    eventually(NEVER_APPLIED, || {
        let asked = reenter(&machine, SessionId::generate(), Some(GENERAL), &folder.cwd);
        refused = asked.err();
        refused.is_some()
    });
    let agent = create_in(
        rig,
        Some(GENERAL),
        Some(ALIAS),
        Some(id.clone()),
        definition(&folder.cwd),
    );
    let agent = agent.agent.id;
    let sender = Machine::linked(rig);
    mail(&sender, ALIAS);
    noted(
        rig,
        &agent,
        &format!("{HOST_REFUSED}: {}", refused.unwrap()),
    );

    folder
        .hub
        .spaces()
        .move_agent(agent, space, TESTER)
        .unwrap();

    let session = folder.host.session();
    eventually(NEVER_DELIVERED, || session.has_pending());
}

/// A session that stays in General reaches the agent once it is shared again.
#[test_case(false ; "asleep")]
#[test_case(true ; "running")]
fn an_agent_on_a_linked_machine_moves_with_its_project(running: bool) {
    let folder = AgentFolder::synced();
    let AgentFolder {
        linked: Linked { rig, id, .. },
        hub,
        host,
        cwd,
        ..
    } = &folder;
    let agent = create(rig, Some(ALIAS), Some(id.clone()), definition(cwd));
    let agent = agent.agent.id.to_string();
    let sender = Machine::linked(rig);
    let watcher = sender.register(None);
    let reached_by = |name: &str| {
        mail(&sender, name);
        let session = host.session();
        eventually(NEVER_DELIVERED, || session.has_pending());
        session.claim().unwrap().commit();
        session.session_id()
    };
    let conversation = reached_by(ALIAS);
    if !running {
        host.stop_conversations();
        eventually(STILL_HELD, || listing(&watcher, conversation).is_none());
    }

    let space = folder.moved();

    eventually(NEVER_FOLLOWED, || {
        hub.spaces().tree().unwrap().home(SpaceItem::Agent, &agent) == space
    });
    let access = Some(ItemAccess::Use);
    hub.spaces()
        .share(SpaceItem::Agent, &agent, GENERAL, access, TESTER)
        .unwrap();
    let shared = format!("{ALIAS}#{agent}");
    let renamed = || {
        eventually(NEVER_FOLLOWED, || {
            listing(&watcher, conversation).is_some_and(|peer| peer.handle == Some(shared.clone()))
        });
    };
    // Before any mail, which has the machine tell its roster anyway.
    if running {
        renamed();
    }
    assert_eq!(reached_by(&shared), conversation);
    renamed();
    let (last, _) = host.opens().pop().unwrap();
    assert!(running || last["space"] == json!(space), "{last}");
}

#[test]
fn a_paused_hub_wakes_no_agent_until_it_resumes() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let _node = machine.start(&host);
    rig.until_online(&machine.id, true);
    machine.agent(&rig, Some(ALIAS));
    let sender = Machine::linked(&rig);
    let pause = |path| {
        let reply = rig.send(Method::POST, path, None);
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        serde_json::from_str::<MailPause>(&reply.body).unwrap()
    };

    assert!(pause(MAIL_PAUSE_PATH).paused);
    mail(&sender, ALIAS);

    assert!(listed_inbox(&rig).paused);
    assert!(host.opens().is_empty());
    assert!(!pause(MAIL_RESUME_PATH).paused);
    eventually(NEVER_DELIVERED, || host.session().has_pending());
    assert!(!listed_inbox(&rig).paused);
}

#[derive(Debug, Clone, Copy)]
enum Unavailable {
    Stopped,
    Revoked,
    WakeNotGranted,
}

#[test_case(Unavailable::Stopped, NODE_STOPPED; "stopped_node")]
#[test_case(Unavailable::Revoked, NODE_REVOKED; "revoked_node")]
#[test_case(Unavailable::WakeNotGranted, &Refusal::NotGranted { scope: Scope::MailWake }.to_string(); "node_without_the_wake_scope")]
fn mail_for_an_agent_whose_node_cannot_open_it_stays_queued(
    unavailable: Unavailable,
    expected: &str,
) {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let agent = machine.agent(&rig, Some(ALIAS));
    let _nodes: Vec<StopOnDrop> = match unavailable {
        Unavailable::Stopped => Vec::new(),
        Unavailable::Revoked => {
            assert_eq!(rig.revoke(&machine.id), StatusCode::NO_CONTENT);
            Vec::new()
        }
        Unavailable::WakeNotGranted => {
            let node = machine.start(&host);
            rig.until_online(&machine.id, true);
            let granted = json!({ SCOPES_FIELD: [Scope::Sessions, Scope::Mail] });
            let changed = rig.send(Method::PATCH, &node_path(&machine.id), Some(granted));
            assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
            vec![node]
        }
    };
    let sender = Machine::linked(&rig);

    mail(&sender, ALIAS);

    noted(&rig, &agent.agent.id, expected);
    assert!(host.opens().is_empty());
}

/// The wake that found the node stopped backs off longer than [`super::WAIT`],
/// so only the node's link offering the mail again wakes the agent in time. It
/// started nothing, so the agent still has the one wake an hour it may take.
#[test]
fn mail_queued_while_its_agents_node_was_stopped_wakes_the_agent_once_the_node_links() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let definition = AgentDefinition {
        wake: WakeLimits {
            max_concurrent: NonZeroU32::MIN,
            per_hour: NonZeroU32::MIN,
        },
        ..machine.definition()
    };
    let agent = create(&rig, Some(ALIAS), Some(machine.id.clone()), definition);
    let sender = Machine::linked(&rig);
    mail(&sender, ALIAS);
    noted(&rig, &agent.agent.id, NODE_STOPPED);

    let _node = machine.start(&host);

    let woken = host.session();
    eventually(NEVER_DELIVERED, || woken.has_pending());
}

/// What lets a machine that its hub does not manage hold sessions again.
#[derive(Clone, Copy)]
enum Unblocked {
    Managed,
    Unused,
}

/// A wake that found the machine blocked backs off longer than
/// [`super::WAIT`], and so does a drain that an open conversation could not
/// take. A pass of the triggers offers the mail once for each change of the
/// spaces, here while the machine is still blocked. So only what unblocks the
/// machine delivers the mail in time.
#[test_matrix([false, true], [Unblocked::Managed, Unblocked::Unused])]
fn mail_for_an_agent_waits_while_its_machine_may_hold_no_session(open: bool, unblocked: Unblocked) {
    let rig = routing_mail(None);
    let links = rig.hub.server.links().unwrap();
    let machine = AgentMachine::paired(&rig);
    let trust = LinkStore::open(machine.state.path()).unwrap();
    manage_hub(&trust, None).unwrap();
    let host = AgentHost::new(machine.peers.clone());
    let _node = machine.start(&host);
    rig.until_online(&machine.id, true);
    let agent = machine.holding_agent(&rig, Some(ALIAS));
    let sender = Machine::linked(&rig);
    let before = usize::from(open);
    if open {
        mail(&sender, ALIAS);
        eventually(NEVER_DELIVERED, || host.held() == before);
    }
    let database = SessionDatabase::open_state(&rig.hub.state_dir).unwrap();
    let space = database.spaces().made(SPACE_NAME);
    assert!(links.spaces().look());

    mail(&sender, ALIAS);

    let listed = rig.node(&machine.id).unwrap();
    let blocked = listed[SPACES_FIELD][BLOCKED_FIELD].as_str().unwrap();
    noted(&rig, &agent.agent.id, blocked);
    assert_eq!([host.opens().len(), host.held()], [before; 2]);

    match unblocked {
        Unblocked::Managed => drop(manage_hub(&trust, Some(HUB_LABEL)).unwrap()),
        Unblocked::Unused => database.spaces().delete(space, GENERAL, TESTER).unwrap(),
    }
    pass(&rig, now_ms());
    eventually(NEVER_DELIVERED, || host.held() > before);
}

/// Nothing queues mail to the own address of a session.
#[test]
fn mail_to_a_session_is_refused_while_its_machine_may_hold_none() {
    let rig = routing_mail(None);
    let links = rig.hub.server.links().unwrap();
    let [sender, recipient] = [(); 2].map(|()| Machine::linked(&rig));
    let [from, to] = [&sender, &recipient].map(|machine| machine.register(None));
    let target = listed(&from, to.session_id()).target;
    new_space(&rig, SPACE);
    assert!(links.spaces().look());

    let request = RequestIdentity::Call(REQUEST.into());
    let receipt = block_on(from.send(&target, TEXT, None, request)).unwrap();

    let blocked = links.blocked(&recipient.id).unwrap();
    assert_eq!(receipt.status, STATUS_UNAVAILABLE);
    assert_eq!(
        receipt.reason,
        Some(format!("{RECIPIENT_BLOCKED} {blocked}"))
    );
    assert!(!to.has_pending());
}

#[test]
fn mail_for_an_agent_whose_node_paused_remote_control_stays_queued() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let (_node, policy) = machine.started(&host);
    rig.until_online(&machine.id, true);
    let agent = machine.agent(&rig, Some(ALIAS));
    policy.set_paused(true).unwrap();
    eventually(NEVER_PAUSED, || {
        rig.node(&machine.id).is_some_and(|node| {
            node[INSTANCES_FIELD][0][POLICY_FIELD][PAUSED_FIELD].as_bool() == Some(true)
        })
    });
    let sender = Machine::linked(&rig);

    mail(&sender, ALIAS);

    noted(&rig, &agent.agent.id, CONTROL_PAUSED);
    assert!(host.opens().is_empty());
    let problem = listed_inbox(&rig).items.pop().unwrap();
    assert_eq!(
        (problem.kind, problem.agent, problem.reason.as_deref()),
        (
            ItemKind::QueueProblem,
            Some(agent.agent.id),
            Some(CONTROL_PAUSED)
        )
    );
}

#[test]
fn the_inbox_summary_requires_a_credential() {
    let rig = routing_mail(None);
    let reply = rig
        .hub
        .send(Method::GET, INBOX_SUMMARY_PATH, |request| request);
    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
}

#[test]
fn the_inbox_summary_refuses_unavailable_messaging_instead_of_reporting_zero() {
    let rig = Rig::around(TestServer::start_with_access(Access {
        idle: true,
        ..Access::default()
    }));
    let reply = rig.send(Method::GET, INBOX_SUMMARY_PATH, None);
    assert_eq!(
        reply.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        reply.body
    );
    assert_eq!(reason(&reply), UNAVAILABLE);
}

#[test_case(Some(BlockKind::Secret), "secret"; "named_block")]
#[test_case(None, "blocked"; "unspecified_block")]
fn the_inbox_summary_only_names_blocked_agent_conversations(
    block: Option<BlockKind>,
    expected: &str,
) {
    let session = SessionId::generate();
    let showing = Arc::new(Showing::default());
    for id in [session, SessionId::generate()] {
        showing.tell(
            id,
            Activity::new(PaneState::Blocked(block), Vec::new(), Vec::new()),
        );
    }
    let linked = Linked::start_with(TestNode::showing(showing));
    let rig = &linked.rig;
    let agent = create(
        rig,
        Some(ALIAS),
        Some(linked.id.clone()),
        definition(rig.hub.state_dir.persistent_path()),
    );
    AgentRegistry::open(&rig.hub.state_dir)
        .unwrap()
        .bind_conversation(&agent.agent.id, &session, None, now_ms())
        .unwrap();
    eventually(NEVER_LISTED_APPROVAL, || {
        listed_inbox(rig).items.iter().any(|item| {
            item.kind == ItemKind::Approval
                && item.session == Some(session)
                && item.node.as_ref() == Some(&linked.id)
        })
    });

    let mut summary = totals(0, 0, 0, 0);
    summary["approvals"] = json!([{"node": linked.id, "session": session, "block": expected}]);
    assert_eq!(inbox_summary(rig), summary);
}

#[test]
fn the_inbox_lists_held_mail_whose_decision_goes_to_its_holder() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let _node = machine.start(&host);
    rig.until_online(&machine.id, true);
    let agent = machine.holding_agent(&rig, Some(ALIAS));
    let sender = Machine::linked(&rig);
    let mut versions = StatusStream::open(&rig);
    let opened = inbox_version(&mut versions, &rig, 0);
    mail(&sender, ALIAS);
    let woken = host.session();
    eventually(NEVER_DELIVERED, || !woken.held().is_empty());
    let held = held_item(&rig);
    let row = held.row.unwrap();
    let review = rig.send(Method::GET, &at_row(REVIEW_PATH, row), None);
    assert_eq!(review.status, StatusCode::OK, "{}", review.body);
    let review: ReviewReply = serde_json::from_str(&review.body).unwrap();

    let stale = decide(&rig, row, review.review.token, STALE_REVISION);
    assert_eq!(inbox_summary(&rig), totals(1, 0, 0, 0));
    let decided = decide(&rig, row, review.review.token, &review.revision);

    inbox_version(&mut versions, &rig, opened + 1);
    assert_eq!(
        (held.agent, held.alias.as_deref()),
        (Some(agent.agent.id), Some(ALIAS))
    );
    assert_eq!(held.sender.unwrap().text, TEXT);
    assert_eq!(review.review.text, TEXT);
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(reason(&stale), STALE_REVIEW);
    assert_eq!(decided.status, StatusCode::OK, "{}", decided.body);
    eventually(NEVER_DECIDED, || woken.held().is_empty());
    eventually(NEVER_DECIDED, || {
        listed_inbox(&rig)
            .items
            .iter()
            .all(|item| item.kind != ItemKind::Held)
    });
    assert_eq!(inbox_summary(&rig), totals(0, 0, 0, 0));
}

/// The space `SPACE`, whose budget of a dollar a day is spent.
fn spent_space(rig: &Rig) -> SpaceId {
    let space = new_space(rig, SPACE);
    set_budget(&rig.hub.state_dir, space, DOLLAR);
    let database = SessionDatabase::open_state(&rig.hub.state_dir).unwrap();
    let spend = SpaceSpend::new(DOLLAR, 0);
    database.spaces().charge(space, spend).unwrap();
    space
}

/// The spent budgets the inbox lists, which its summary counts.
fn listed_budgets(rig: &Rig) -> Vec<BudgetItem> {
    let items = listed_inbox(rig).items.into_iter();
    let budgets: Vec<_> = items.filter_map(|item| item.budget).map(|it| *it).collect();
    assert_eq!(inbox_summary(rig)["budget"], budgets.len());
    budgets
}

#[test]
fn a_spent_budget_waits_once_per_space() {
    let rig = routing_mail(None);
    set_budget(&rig.hub.state_dir, new_space(&rig, OTHER_SPACE), DOLLAR);
    let space = spent_space(&rig);

    let items = listed_inbox(&rig).items;

    let [item] = items.as_slice() else {
        panic!("{items:?}");
    };
    let budget = item.budget.as_deref().unwrap();
    assert_eq!(
        (item.kind, budget.space, budget.name.as_str()),
        (ItemKind::Budget, space, SPACE)
    );
    let reason = item.reason.as_deref().unwrap();
    assert!(reason.starts_with(DOLLAR_SPENT), "{reason}");
    assert_eq!(listed_budgets(&rig).len(), 1);
}

#[test]
fn a_raised_budget_leaves_the_inbox() {
    let rig = routing_mail(None);
    let space = spent_space(&rig);
    let before = listed_budgets(&rig).len();

    set_budget(&rig.hub.state_dir, space, 2.0 * DOLLAR);

    assert_eq!(before, 1);
    assert_eq!(listed_budgets(&rig), []);
}

/// Lets the work of `space` wait until its budget starts over.
fn later(rig: &Rig, space: SpaceId) -> Reply {
    let path = PUT_OFF_PATH.replace(SPACE_PLACEHOLDER, &space.to_string());
    rig.send(Method::POST, &path, None)
}

#[test]
fn a_budget_put_off_leaves_the_inbox() {
    let rig = routing_mail(None);
    let space = spent_space(&rig);

    let unknown = later(&rig, SpaceId::generate());
    let before = listed_budgets(&rig).len();
    let known = later(&rig, space);

    assert_eq!(unknown.status, StatusCode::NOT_FOUND, "{}", unknown.body);
    assert_eq!(reason(&unknown), ITEM_NOT_FOUND);
    assert_eq!(before, 1);
    assert_eq!(known.status, StatusCode::NO_CONTENT, "{}", known.body);
    assert_eq!(listed_budgets(&rig), []);
}

/// The server's own secret opens the API to agents with a shell, which are no
/// owner.
#[test]
fn only_a_device_puts_a_budget_off() {
    let mut rig = routing_mail(None);
    let space = spent_space(&rig);
    rig.token = rig.hub.server.secret().expose().to_owned();

    let refused = later(&rig, space);

    assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
    assert_eq!(listed_budgets(&rig).len(), 1);
}

/// One pass of the hub's app triggers at `now`.
fn pass(rig: &Rig, now: u64) {
    let triggers = rig.hub.server.triggers();
    triggers.pass(now, &CancelToken::none());
}

/// Puts a file where `rig`'s hub stores its apps, so that the store no longer
/// opens.
fn break_apps(rig: &Rig) {
    let state = &rig.hub.state_dir;
    drop(shared(state).unwrap());
    let apps = state.persistent_path().join(APPS_DIR);
    fs::remove_dir_all(&apps).unwrap();
    fs::write(&apps, []).unwrap();
    release(state);
    assert!(shared(state).is_err());
}

#[test_case(false; "beside_the_apps")]
#[test_case(true; "while_the_apps_do_not_open")]
fn a_spent_budget_moves_the_inbox_version(broken: bool) {
    let rig = routing_mail(None);
    if broken {
        break_apps(&rig);
    }
    let versions = rig.hub.server.links().unwrap().inbox_changes();
    let after_a_pass = || {
        pass(&rig, now_ms());
        *versions.borrow()
    };
    let before = after_a_pass();

    spent_space(&rig);

    let told = after_a_pass();
    assert!(told > before, "{told}");
    assert_eq!(after_a_pass(), told);
}

/// Pauses the space of `agent`, or lets it run again.
fn pause_home(rig: &Rig, agent: &AgentId, paused: bool) {
    let registry = AgentRegistry::open(&rig.hub.state_dir).unwrap();
    let space = registry.home(agent).unwrap();
    let spaces = registry.spaces();
    spaces.changed(space, |space| space.paused = paused);
}

/// A hub that holds mail for the agent it answers, whose space is paused.
fn holding_for_a_paused_space() -> (Rig, AgentId) {
    let rig = routing_mail(None);
    let (agent, shared) = shared_agent(&rig);
    pause_home(&rig, &agent, true);
    mail(&Machine::linked(&rig), &shared);
    noted(&rig, &agent, SPACE_PAUSED);
    (rig, agent)
}

#[test_case(false; "beside_the_apps")]
#[test_case(true; "while_the_apps_do_not_open")]
fn a_pass_offers_held_mail_again_after_a_resume(broken: bool) {
    let (rig, agent) = holding_for_a_paused_space();
    if broken {
        break_apps(&rig);
    }
    pass(&rig, now_ms());

    pause_home(&rig, &agent, false);
    pass(&rig, now_ms());

    noted(&rig, &agent, NO_AGENT_HOST);
}

#[test]
fn a_pass_offers_mail_again_that_a_read_error_held() {
    let (rig, agent) = holding_for_a_paused_space();
    pass(&rig, now_ms());
    hide_spaces(&rig.hub.state_dir, true);
    let router = rig.hub.server.links().unwrap().mail_router().unwrap();
    block_on(router.offer_waiting().unwrap().unwrap());
    noted(&rig, &agent, LIMITS_UNREAD);

    hide_spaces(&rig.hub.state_dir, false);
    pass(&rig, now_ms());

    noted(&rig, &agent, SPACE_PAUSED);
}

#[test]
fn a_hub_that_started_without_its_spaces_still_holds_mail_for_a_paused_one() {
    let rig = routing_mail(None);
    let (agent, shared) = shared_agent(&rig);
    pause_home(&rig, &agent, true);
    hide_spaces(&rig.hub.state_dir, true);
    let rig = Rig::around(rig.hub.restart_with_access(messaging(None)));
    hide_spaces(&rig.hub.state_dir, false);

    mail(&Machine::linked(&rig), &shared);

    noted(&rig, &agent, SPACE_PAUSED);
}

/// The agent's own pause, lifted without telling the hub, stands for a budget
/// that starts over.
#[test]
fn a_pass_offers_held_mail_again_on_a_new_utc_day() {
    let rig = routing_mail(None);
    let (agent, shared) = shared_agent(&rig);
    let set = |lifecycle| {
        let mut registry = AgentRegistry::open(&rig.hub.state_dir).unwrap();
        registry.set_lifecycle(&agent, lifecycle, now_ms()).unwrap();
    };
    set(Lifecycle::Paused);
    mail(&Machine::linked(&rig), &shared);
    pass(&rig, now_ms());
    set(Lifecycle::Active);

    pass(&rig, now_ms() + DAY_MS);

    noted(&rig, &agent, NO_AGENT_HOST);
}

#[test]
fn a_restarted_hub_offers_held_mail_again() {
    let (rig, agent) = holding_for_a_paused_space();
    pause_home(&rig, &agent, false);

    let rig = Rig::around(rig.hub.restart_with_access(messaging(None)));

    noted(&rig, &agent, NO_AGENT_HOST);
}

/// Queues work on the hub's history for a group of `space` that a member
/// claimed and screening paused, as a node's member reports it.
fn paused_work(rig: &Rig, space: SpaceId, count: usize) {
    let group = scoped(space, WORK_GROUP);
    let now = u64::try_from(Timestamp::now().as_millisecond()).unwrap();
    let retention = history_retention(&MessagingConfig::default());
    let mut log = MessageLog::open(&rig.hub.state_dir, &retention, now).unwrap();
    log.create_group(
        &group,
        &[WORK_TOPIC.to_owned()],
        &GroupPolicy::default(),
        now,
    )
    .unwrap();
    let worker = Worker {
        session: WORK_MEMBER.to_owned(),
        route: WORK_MEMBER.to_owned(),
        name: None,
        handle: None,
    };
    for index in 0..count {
        let message = NewMessage {
            message_id: format!("{WORK_PUBLISHER}-{index}"),
            audience: MessageAudience::Topic(scoped(space, WORK_TOPIC)),
            sender: MessageSender {
                route: WORK_PUBLISHER.to_owned(),
                session: WORK_PUBLISHER.to_owned(),
                name: WORK_PUBLISHER.to_owned(),
                handle: None,
                cwd: None,
                mode: BUILD_MODE.to_owned(),
                permission: ASK_CEILING.to_owned(),
                external: true,
                hook: None,
                node: None,
                token: None,
                node_label: None,
                hold: false,
                space: None,
            },
            text: TEXT.to_owned(),
            reply_to: None,
            created_ms: now,
            thread: None,
        };
        log.record_publication(&message, &[], usize::MAX).unwrap();
        let claimed = log
            .claim_work(&worker, slice::from_ref(&group), now, |_| true)
            .unwrap()
            .unwrap();
        log.pause_work(
            &claimed.work.name,
            &claimed.token,
            true,
            HELD_SCREENED_WORK,
            now,
        )
        .unwrap();
    }
}

#[test]
fn the_inbox_summary_counts_paused_work_beyond_the_list_cap_without_previews() {
    let rig = routing_mail(None);
    let count = MAX_PAUSED_WORK + 1;
    paused_work(&rig, GENERAL, count);
    assert_eq!(listed_inbox(&rig).more.work_review, 1);
    assert_eq!(inbox_summary(&rig), totals(0, 0, 0, count));
}

fn paused_item(rig: &Rig) -> Option<InboxItem> {
    listed_inbox(rig)
        .items
        .into_iter()
        .find(|item| item.kind == ItemKind::WorkReview)
}

fn review_work(rig: &Rig, work: &str, revision: u64, action: WorkReview) -> Reply {
    let request = WorkReviewRequest { action, revision };
    rig.send(
        Method::POST,
        &WORK_REVIEW_PATH.replace(WORK_PLACEHOLDER, work),
        Some(serde_json::to_value(request).unwrap()),
    )
}

#[test_case(WorkReview::Retry, WorkState::Pending; "retry")]
#[test_case(WorkReview::Cancel, WorkState::Cancelled; "cancel")]
fn the_inbox_lists_paused_group_work_its_owner_retries_or_cancels(
    action: WorkReview,
    expected: WorkState,
) {
    let rig = routing_mail(None);
    let mut versions = StatusStream::open(&rig);
    let opened = inbox_version(&mut versions, &rig, 0);
    paused_work(&rig, GENERAL, 1);
    let mut item = None;
    eventually(NEVER_LISTED_WORK, || {
        item = paused_item(&rig);
        item.is_some()
    });
    let item = item.unwrap();
    let work = item.work.as_deref().unwrap();
    let sender = item.sender.as_ref().unwrap();

    let stale = review_work(&rig, &work.name, work.revision + 1, action);
    let missing = review_work(&rig, UNKNOWN_WORK, work.revision, action);
    let reviewed = review_work(&rig, &work.name, work.revision, action);
    let again = review_work(&rig, &work.name, work.revision, action);

    assert_eq!(
        (work.group.as_str(), item.reason.as_deref(), item.agent),
        (WORK_GROUP, Some(HELD_SCREENED_WORK), None)
    );
    assert_eq!(
        (
            sender.sender_name.as_str(),
            sender.text.as_str(),
            sender.external
        ),
        (WORK_PUBLISHER, TEXT, true)
    );
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(reason(&stale), STALE_REVIEW);
    assert_eq!(missing.status, StatusCode::NOT_FOUND, "{}", missing.body);
    assert_eq!(reason(&missing), ITEM_NOT_FOUND);
    assert_eq!(reviewed.status, StatusCode::OK, "{}", reviewed.body);
    let reviewed: WorkReviewReply = serde_json::from_str(&reviewed.body).unwrap();
    assert_eq!(reviewed.state, expected);
    assert_eq!(again.status, StatusCode::CONFLICT, "{}", again.body);
    assert_eq!(reason(&again), STALE_REVIEW);
    inbox_version(&mut versions, &rig, opened + 1);
    assert_eq!(paused_item(&rig), None);
    assert_eq!(inbox_summary(&rig), totals(0, 0, 0, 0));
}

#[test]
fn the_inbox_names_an_agent_with_its_space_and_who_wrote_to_it_from_another() {
    let rig = routing_mail(None);
    let (agent, shared) = shared_agent(&rig);
    let sender = Machine::linked(&rig);

    mail(&sender, &shared);
    noted(&rig, &agent, NO_AGENT_HOST);

    let problem = listed_inbox(&rig).items.pop().unwrap();
    let from = problem.sender.unwrap();
    assert_eq!(problem.alias, Some(named(SPACE, ALIAS)));
    assert_eq!(
        from.sender_machine.map(|machine| machine.id),
        Some(sender.id.clone())
    );
    assert!(!from.sender_name.is_empty());
}

#[test]
fn paused_work_of_a_group_outside_general_names_its_space() {
    let rig = routing_mail(None);
    paused_work(&rig, new_space(&rig, SPACE), 1);

    let work = paused_item(&rig).unwrap().work.unwrap();

    assert_eq!(work.group, named(SPACE, WORK_GROUP));
}

#[test]
fn a_decision_on_mail_no_longer_held_is_not_found() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let _node = machine.start(&host);
    rig.until_online(&machine.id, true);
    machine.holding_agent(&rig, Some(ALIAS));
    let sender = Machine::linked(&rig);
    mail(&sender, ALIAS);
    let woken = host.session();
    eventually(NEVER_DELIVERED, || !woken.held().is_empty());
    let row = held_item(&rig).row.unwrap();
    let review = rig.send(Method::GET, &at_row(REVIEW_PATH, row), None);
    let review: ReviewReply = serde_json::from_str(&review.body).unwrap();
    let first = decide(&rig, row, review.review.token, &review.revision);
    assert_eq!(first.status, StatusCode::OK, "{}", first.body);

    let again = decide(&rig, row, review.review.token, &review.revision);

    assert_eq!(again.status, StatusCode::NOT_FOUND, "{}", again.body);
    assert_eq!(reason(&again), ITEM_NOT_FOUND);
}

fn messaging_status(rig: &Rig) -> SetupReport {
    let reply = rig.send(Method::GET, MESSAGING_STATUS_PATH, None);
    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    serde_json::from_str(&reply.body).unwrap()
}

/// Whether the hub's status says the agent `id` wakes, and why not.
fn wakes(report: &SetupReport, id: &AgentId) -> (bool, Option<String>) {
    let HubReach::Local { status } = &report.facts.hub else {
        panic!("expected the hub's own status, got {report:?}");
    };
    let agent = status
        .agents
        .iter()
        .find(|agent| agent.agent == *id)
        .unwrap();
    (agent.wakeable, agent.reason.clone())
}

#[test]
fn the_messaging_status_says_which_agents_wake_once_their_node_links() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let host = AgentHost::new(machine.peers.clone());
    let agent = machine.agent(&rig, Some(ALIAS)).agent.id;

    let unlinked = messaging_status(&rig);
    let _node = machine.start(&host);
    rig.until_online(&machine.id, true);
    let linked = messaging_status(&rig);

    assert!(unlinked.passed && unlinked.facts.messaging, "{unlinked:?}");
    assert_eq!(
        wakes(&unlinked, &agent),
        (false, Some(NODE_UNLINKED.to_owned()))
    );
    assert_eq!(wakes(&linked, &agent), (true, None));
}

/// A hub that opens the agents pinned to its own node in `cwd`, on its own host.
fn opening_its_own(cwd: &Path) -> (Rig, Arc<AgentHost>) {
    let own = PeerHost::unlinked_in(cwd.to_owned(), Arc::default()).unwrap();
    let host = AgentHost::new(own.clone());
    let rig = Rig::around(TestServer::start_hosting_with_access(
        Arc::clone(&host) as Arc<dyn AcpConnector>,
        messaging(Some(own)),
    ));
    (rig, host)
}

/// Nothing says by then that it has a conversation, so the move goes through.
#[test]
fn an_agent_moved_while_its_conversation_opens_goes_back_to_it() {
    let peers_dir = private_dir();
    let cwd = peers_dir.path().canonicalize().unwrap();
    let (rig, host) = opening_its_own(&cwd);
    let agent = create(&rig, Some(ALIAS), None, holding(&cwd)).agent.id;
    let space = new_space(&rig, SPACE);
    let hub = database(rig.hub.state_dir.persistent_path());
    let state = rig.hub.state_dir.clone();
    let moving = move || {
        let hub = database(state.persistent_path());
        hub.spaces().move_agent(agent, space, TESTER).unwrap();
    };
    assert!(host.meanwhile.set(Box::new(moving)).is_ok());
    let sender = Machine::linked(&rig);

    mail(&sender, ALIAS);

    host.session();
    eventually(NEVER_FOLLOWED, || {
        let tree = hub.spaces().tree().unwrap();
        tree.home(SpaceItem::Agent, &agent.to_string()) == GENERAL
    });
}

/// The project of a stored one may move, and takes both along, while it opens.
#[test_case(false ; "a_new_one")]
#[test_case(true ; "a_stored_one")]
fn an_agent_is_held_to_where_its_conversation_opened(stored: bool) {
    let directory = private_dir();
    let state = state_dir(&directory);
    let cwd = state.persistent_path();
    let mut hub = database(cwd);
    let [opened_in, moved_to] = [SPACE, OTHER_SPACE].map(|name| hub.spaces().made(name));
    let agent = NewAgent {
        id: AgentId::generate(),
        node: HUB_LABEL.to_owned(),
        origin_hub: HUB_LABEL.to_owned(),
        generated: false,
        created_ms: now_ms(),
    };
    let mut registry = AgentRegistry::open(&state).unwrap();
    registry
        .create(opened_in, &agent, None, &definition(cwd), now_ms())
        .unwrap();
    let opened = registry
        .bind_conversation(&agent.id, &SessionId::generate(), None, now_ms())
        .unwrap();
    hub.spaces().move_agent(agent.id, moved_to, TESTER).unwrap();
    if stored {
        save(&mut hub, opened.session, moved_to, SESSION_NAME);
    }

    settle(&state, &agent.node, &opened, opened_in).unwrap();

    let home = if stored { moved_to } else { opened_in };
    assert_eq!(registry.home(&agent.id).unwrap(), home);
    let moved = hub.spaces().move_agent(agent.id, GENERAL, TESTER);
    assert!(matches!(moved, Err(SpaceError::Bound)));
}

#[test]
fn mail_wakes_an_agent_pinned_to_the_hubs_own_node_on_its_own_host() {
    let peers_dir = private_dir();
    let cwd = peers_dir.path().canonicalize().unwrap();
    let (rig, host) = opening_its_own(&cwd);
    let hub = (LinkStore::open(rig.hub.state_dir.persistent_path())
        .unwrap()
        .identity()
        .public())
    .node_id()
    .to_string();
    let agent = create(&rig, Some(ALIAS), None, holding(&cwd));
    let sender = Machine::linked(&rig);

    mail(&sender, ALIAS);

    let woken = host.session();
    eventually(NEVER_DELIVERED, || !woken.held().is_empty());
    assert_eq!(agent.agent.node, hub);
    let (params, controller) = host.opens().pop().unwrap();
    assert!(controller.starts_with(MAIL_CONTROLLER), "{controller}");
    assert_eq!(params["agentId"], agent.agent.id.to_string());
    let row = held_item(&rig).row.unwrap();
    let review = rig.send(Method::GET, &at_row(REVIEW_PATH, row), None);
    assert_eq!(review.status, StatusCode::OK, "{}", review.body);
}

#[test]
fn a_restarted_node_process_wakes_the_same_conversation_without_a_duplicate() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let first_host = AgentHost::new(machine.peers.clone());
    let first_node = machine.start(&first_host);
    rig.until_online(&machine.id, true);
    machine.holding_agent(&rig, Some(ALIAS));
    let sender = Machine::linked(&rig);
    mail(&sender, ALIAS);
    let first = first_host.session();
    eventually(NEVER_DELIVERED, || !first.held().is_empty());
    let delivered: Vec<String> = first
        .held()
        .into_iter()
        .map(|held| held.message_id)
        .collect();
    drop(first);
    first_host.stop_conversations();
    drop(first_node);
    rig.until_online(&machine.id, false);
    let second_host = AgentHost::new(machine.peers.clone());
    let _second_node = machine.start(&second_host);
    rig.until_online(&machine.id, true);

    mail(&sender, ALIAS);

    let second = second_host.session();
    let mut held = Vec::new();
    eventually(NEVER_DELIVERED, || {
        held = second
            .held()
            .into_iter()
            .map(|held| held.message_id)
            .collect();
        held.iter().any(|id| !delivered.contains(id))
    });
    let distinct: HashSet<&String> = held.iter().collect();
    assert_eq!(distinct.len(), held.len(), "{held:?}");
    let opens: Vec<Value> = first_host
        .opens()
        .into_iter()
        .chain(second_host.opens())
        .map(|(params, _)| params)
        .collect();
    assert_eq!(opens.len(), 2);
    assert_eq!(opens[0]["conversationId"], opens[1]["conversationId"]);
    assert_eq!(
        [&opens[0]["generation"], &opens[1]["generation"]],
        [&json!(1), &json!(2)]
    );
}

#[test]
fn resuming_an_agent_outside_general_wakes_it_for_the_mail_of_its_pause() {
    let rig = routing_mail(None);
    let (agent, shared) = shared_agent(&rig);
    let change = |path| {
        let name = encoded(&named(SPACE, ALIAS));
        let changed = rig.send(Method::POST, &at(path, &name), None);
        assert_eq!(changed.status, StatusCode::OK, "{}", changed.body);
    };
    change(PAUSE_PATH);
    let sender = Machine::linked(&rig);
    mail(&sender, &shared);
    let mut store = SqliteMailStore::open(&rig.hub.state_dir).unwrap();
    let waiting = store.queued(&agent).unwrap().into_iter();
    assert_eq!(waiting.map(|row| row.problem).collect::<Vec<_>>(), [None]);

    change(RESUME_PATH);

    noted(&rig, &agent, NO_AGENT_HOST);
}

#[test]
fn an_agent_is_named_with_its_space_or_by_an_alias_no_other_space_has() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let new = |space| {
        create_in(
            &rig,
            space,
            Some(ALIAS),
            Some(machine.id.clone()),
            machine.definition(),
        )
    };
    let show = |name: &str| rig.send(Method::GET, &at(AGENT_PATH, &encoded(name)), None);
    let shown = |name: &str| -> AgentView { serde_json::from_str(&show(name).body).unwrap() };
    let space = new_space(&rig, SPACE);
    let agent = new(Some(space));

    assert_eq!(agent.space, space);
    assert_eq!(shown(ALIAS), agent);

    let other = new(Some(new_space(&rig, OTHER_SPACE)));
    let ambiguous = show(ALIAS);
    let general = new(None);

    assert_eq!(
        ambiguous.status,
        StatusCode::BAD_REQUEST,
        "{}",
        ambiguous.body
    );
    assert_eq!(reason(&ambiguous), SPACE_REFUSED);
    for space in [SPACE, OTHER_SPACE] {
        let name = named(space, ALIAS);
        assert!(ambiguous.body.contains(&name), "{}", ambiguous.body);
    }
    assert_eq!(shown(ALIAS), general);
    assert_eq!(shown(&named(SPACE, ALIAS)), agent);
    assert_eq!(shown(&named(OTHER_SPACE, ALIAS)), other);
}

#[test]
fn an_edit_naming_a_stale_revision_conflicts() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let agent = machine.agent(&rig, Some(ALIAS));
    let path = at(AGENT_PATH, ALIAS);
    let edit = |revision| {
        let request = EditAgent {
            revision,
            definition: AgentDefinition {
                model: Some(CHANGED_MODEL.to_owned()),
                ..machine.definition()
            }
            .into(),
        };
        rig.send(
            Method::PATCH,
            &path,
            Some(serde_json::to_value(request).unwrap()),
        )
    };
    let first = agent.revision.unwrap().revision;

    let edited = edit(first);
    let stale = edit(first);

    assert_eq!(edited.status, StatusCode::OK, "{}", edited.body);
    let edited: AgentView = serde_json::from_str(&edited.body).unwrap();
    assert_eq!(edited.revision.unwrap().revision, first + 1);
    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(reason(&stale), REVISION_CONFLICT);
}

/// A program from before limits sends the definition back without them.
#[test]
fn an_edit_lifts_the_limits_of_an_agent_only_when_it_names_them() {
    let rig = routing_mail(None);
    let unlimited = definition(rig.hub.state_dir.persistent_path());
    let limited = AgentDefinition {
        limits: serde_json::from_value(json!({ "tools": { "except": [LIMITED_TOOL] } })).unwrap(),
        ..unlimited.clone()
    };
    let agent = create(&rig, Some(ALIAS), None, limited.clone());
    let edited = |request: Value| {
        let reply = rig.send(Method::PATCH, &at(AGENT_PATH, ALIAS), Some(request));
        assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
        let view: AgentView = serde_json::from_str(&reply.body).unwrap();
        view.revision.unwrap()
    };
    let first = agent.revision.unwrap().revision;

    let silent = edited(json!({ "revision": first, "definition": unlimited }));
    let lifting = EditAgent {
        revision: silent.revision,
        definition: unlimited.clone().into(),
    };
    let lifted = edited(serde_json::to_value(lifting).unwrap());

    assert_eq!(silent.definition, limited);
    assert_eq!(lifted.definition, unlimited);
}

#[test]
fn a_retired_alias_is_a_tombstone_until_reclaimed_naming_its_last_agent() {
    let rig = routing_mail(None);
    let machine = AgentMachine::paired(&rig);
    let old = machine.agent(&rig, Some(ALIAS));
    let retired = rig.send(
        Method::POST,
        &format!("{}{RETIRE_SUFFIX}", at(AGENT_PATH, ALIAS)),
        None,
    );
    assert_eq!(retired.status, StatusCode::OK, "{}", retired.body);
    let new = machine.agent(&rig, None);
    let reclaim = |old: AgentId| {
        let request = ReclaimAlias {
            alias: ALIAS.to_owned(),
            old,
        };
        rig.send(
            Method::POST,
            &format!(
                "{}{RECLAIM_SUFFIX}",
                at(AGENT_PATH, &new.agent.id.to_string())
            ),
            Some(serde_json::to_value(request).unwrap()),
        )
    };
    let taken = rig.send(
        Method::POST,
        AGENTS_PATH,
        Some(
            serde_json::to_value(CreateAgent {
                space: None,
                alias: Some(ALIAS.to_owned()),
                node: None,
                definition: machine.definition(),
            })
            .unwrap(),
        ),
    );
    let other = machine.agent(&rig, Some(OTHER_ALIAS));

    let mismatched = reclaim(other.agent.id);
    let reclaimed = reclaim(old.agent.id);

    assert_eq!(taken.status, StatusCode::CONFLICT, "{}", taken.body);
    assert_eq!(reason(&taken), ALIAS_RETIRED);
    assert_eq!(
        mismatched.status,
        StatusCode::CONFLICT,
        "{}",
        mismatched.body
    );
    assert_eq!(reason(&mismatched), RECLAIM_MISMATCH);
    assert_eq!(reclaimed.status, StatusCode::OK, "{}", reclaimed.body);
    let reclaimed: AgentView = serde_json::from_str(&reclaimed.body).unwrap();
    let binding = reclaimed.alias.unwrap();
    assert_eq!(
        (binding.agent, binding.requires_agent_id),
        (new.agent.id, true)
    );
    let shown = rig.send(
        Method::GET,
        &at(AGENT_PATH, &old.agent.id.to_string()),
        None,
    );
    let shown: AgentView = serde_json::from_str(&shown.body).unwrap();
    assert_eq!(shown.alias, None);
}

/// A requester on a linked machine, and a persistent agent answering to
/// `ALIAS` on another, whose owner approves each request it is sent.
struct Commissioning {
    rig: Rig,
    _machine: AgentMachine,
    host: Arc<AgentHost>,
    _node: StopOnDrop,
    _sender: Machine,
    requester: PeerSession,
}

impl Commissioning {
    fn new() -> Self {
        let rig = routing_mail(None);
        let machine = AgentMachine::paired(&rig);
        let host = AgentHost::new(machine.peers.clone());
        let node = machine.start(&host);
        rig.until_online(&machine.id, true);
        machine.holding_agent(&rig, Some(ALIAS));
        let sender = Machine::linked(&rig);
        let requester = sender.register(Some(REQUESTER_ALIAS));
        eventually(NEVER_LINKED, || block_on(requester.list()).is_ok());
        Self {
            rig,
            _machine: machine,
            host,
            _node: node,
            _sender: sender,
            requester,
        }
    }

    /// Requests `TEXT` of the agent, which waits for the owner's approval.
    fn request(&self) -> CommissionView {
        let requested = block_on(self.requester.request_commission(
            &handle_address(ALIAS),
            TEXT,
            COMMISSION_KEY,
            None,
        ))
        .unwrap();
        assert_eq!(requested.receipt.unwrap().status, STATUS_HELD);
        self.awaiting().unwrap()
    }

    /// [`Self::request`], after which the agent moves to the space `SPACE`,
    /// while its requester stays in General.
    fn request_across_spaces(&self) -> CommissionView {
        let requested = self.request();
        let space = new_space(&self.rig, SPACE);
        SessionDatabase::open_state(&self.rig.hub.state_dir)
            .unwrap()
            .spaces()
            .move_agent(requested.commission.assignee, space, TESTER)
            .unwrap();
        requested
    }

    /// The commission the inbox lists as awaiting the owner's approval.
    fn awaiting(&self) -> Option<CommissionView> {
        listed_inbox(&self.rig)
            .items
            .into_iter()
            .find(|item| item.kind == ItemKind::Commission)
            .and_then(|item| item.commission)
            .map(|commission| *commission)
    }

    /// The failed or declined commission the inbox lists for the owner.
    fn failed(&self) -> Option<InboxItem> {
        listed_inbox(&self.rig)
            .items
            .into_iter()
            .find(|item| item.kind == ItemKind::CommissionFailed)
    }

    /// Which commission the inbox lists as failed, once it does, and why.
    fn until_failed(&self) -> (CommissionId, Option<String>) {
        let mut failed = None;
        eventually(NEVER_FAILED, || {
            failed = self.failed();
            failed.is_some()
        });
        let failed = failed.unwrap().commission.unwrap().commission;
        (failed.id, failed.reason)
    }

    fn dismiss(&self, id: &str) -> Reply {
        self.rig.send(Method::POST, &at(DISMISS_PATH, id), None)
    }

    fn decide(&self, path: &str, id: CommissionId, revision: u32, reason: Option<&str>) -> Reply {
        let decision = Decision {
            revision,
            reason: reason.map(str::to_owned),
        };
        self.rig.send(
            Method::POST,
            &at(path, &id.to_string()),
            Some(serde_json::to_value(decision).unwrap()),
        )
    }

    fn guide(&self, id: CommissionId, text: &str, revision: u32) -> Reply {
        let guidance = Guidance {
            text: text.into(),
            interrupt: false,
            revision,
        };
        self.rig.send(
            Method::POST,
            &at(GUIDE_PATH, &id.to_string()),
            Some(serde_json::to_value(guidance).unwrap()),
        )
    }
}

#[test_case(Method::GET, COMMISSIONS_PATH; "list")]
#[test_case(Method::POST, APPROVE_PATH; "approve")]
#[test_case(Method::POST, GUIDE_PATH; "guide")]
fn commissions_refuse_a_request_without_a_credential(method: Method, path: &str) {
    let rig = routing_mail(None);

    let reply = rig
        .hub
        .send(method, &at(path, UNKNOWN_COMMISSION), |request| request);

    assert_eq!(reply.status, StatusCode::UNAUTHORIZED, "{}", reply.body);
}

#[test]
fn an_approved_commission_wakes_its_assignee_which_claims_it_and_leaves_the_inbox() {
    let commissioning = Commissioning::new();
    let waiting = commissioning.request();
    let (id, revision) = (waiting.commission.id, waiting.commission.revision);
    assert_eq!(
        (
            waiting.text.as_deref(),
            waiting.requester_alias.as_deref(),
            waiting.assignee_alias.as_deref(),
            waiting.commission.approval,
        ),
        (
            Some(TEXT),
            Some(REQUESTER_ALIAS),
            Some(ALIAS),
            Approval::Pending
        )
    );
    assert!(commissioning.host.opens().is_empty());

    let stale = commissioning.decide(APPROVE_PATH, id, revision - 1, None);
    let approved = commissioning.decide(APPROVE_PATH, id, revision, None);

    assert_eq!(stale.status, StatusCode::CONFLICT, "{}", stale.body);
    assert_eq!(reason(&stale), REVISION_CONFLICT);
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.body);
    let approved: CommissionView = serde_json::from_str(&approved.body).unwrap();
    assert_eq!(approved.commission.approval, Approval::Approved);
    let woken = commissioning.host.session();
    eventually(NEVER_DELIVERED, || {
        woken.claim().is_some_and(|claim| {
            claim.commit();
            true
        })
    });
    let claimed = block_on(woken.accept_commission(id)).unwrap();
    assert_eq!(claimed.state, CommissionState::InProgress);
    assert_eq!(commissioning.awaiting(), None);
    let listed = commissioning.rig.send(
        Method::GET,
        &format!("{COMMISSIONS_PATH}?state=in_progress&agent={ALIAS}"),
        None,
    );
    let listed: CommissionList = serde_json::from_str(&listed.body).unwrap();
    assert_eq!(
        listed
            .items
            .iter()
            .map(|view| view.commission.id)
            .collect::<Vec<_>>(),
        [id]
    );
}

#[test]
fn a_commission_whose_request_expires_in_a_paused_space_fails_and_tells_only_the_owner_why() {
    let commissioning = Commissioning::new();
    let commission = commissioning.request_across_spaces().commission;
    pause_home(&commissioning.rig, &commission.assignee, true);
    let approved = commissioning.decide(APPROVE_PATH, commission.id, commission.revision, None);
    assert_eq!(approved.status, StatusCode::OK, "{}", approved.body);
    noted(&commissioning.rig, &commission.assignee, SPACE_PAUSED);
    let hub = &commissioning.rig.hub;
    let router = hub.server.links().unwrap().mail_router().unwrap();

    router.sweep(now_ms() + MAIL_RETENTION.as_millis() as u64);

    assert_eq!(
        commissioning.until_failed(),
        (commission.id, Some(REQUEST_EXPIRED.to_owned()))
    );
    let mut listed = listed_inbox(&commissioning.rig).items.into_iter();
    let expired = listed.find(|item| item.kind == ItemKind::Expired).unwrap();
    assert_eq!(expired.reason.as_deref(), Some(SPACE_PAUSED));
    eventually(NEVER_CLAIMED, || commissioning.requester.has_pending());
    assert!(commissioning.host.opens().is_empty());
}

#[test]
fn a_commission_whose_assignee_refuses_the_request_fails_and_mails_its_requester() {
    let commissioning = Commissioning::new();
    let commission = commissioning.request().commission;
    let mut registry = AgentRegistry::open(&commissioning.rig.hub.state_dir).unwrap();
    let current = registry.current(&commission.assignee).unwrap().unwrap();
    let refusing = AgentDefinition {
        inbound_policy: REFUSE_INBOUND.to_owned(),
        ..current.definition
    };
    registry
        .update(&commission.assignee, current.revision, &refusing, now_ms())
        .unwrap();

    commissioning.decide(APPROVE_PATH, commission.id, commission.revision, None);

    assert_eq!(
        commissioning.until_failed(),
        (commission.id, Some(REQUEST_UNDELIVERED.to_owned()))
    );
    eventually(NEVER_CLAIMED, || commissioning.requester.has_pending());
}

#[test]
fn a_commission_names_a_party_outside_general_with_its_space() {
    let commissioning = Commissioning::new();
    commissioning.request_across_spaces();

    let waiting = commissioning.awaiting().unwrap();

    assert_eq!(waiting.assignee_alias, Some(named(SPACE, ALIAS)));
    assert_eq!(waiting.requester_alias.as_deref(), Some(REQUESTER_ALIAS));
}

#[test]
fn a_claimed_commission_shows_where_it_runs_but_never_its_lease() {
    let commissioning = Commissioning::new();
    let waiting = commissioning.request();
    let (id, revision) = (waiting.commission.id, waiting.commission.revision);
    commissioning.decide(APPROVE_PATH, id, revision, None);
    let woken = commissioning.host.session();
    eventually(NEVER_DELIVERED, || {
        woken.claim().is_some_and(|claim| {
            claim.commit();
            true
        })
    });
    block_on(woken.accept_commission(id)).unwrap();

    let shown = commissioning
        .rig
        .send(Method::GET, &at(COMMISSION_PATH, &id.to_string()), None);

    assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
    let view: CommissionView = serde_json::from_str(&shown.body).unwrap();
    let live = view.commission.live.expect(NO_LOCATOR);
    assert_eq!((live.attempt, live.finished_ms), (1, None));
    assert!(
        !live.session.is_empty() && !live.node.is_empty(),
        "{live:?}"
    );
    assert_eq!(
        view.watch,
        Some(WatchPlace {
            node: live.node.clone(),
            machine: None
        })
    );
    assert!(!shown.body.contains(TOKEN_KEY), "{}", shown.body);
}

#[test_case(REQUESTER_ALIAS, true; "its_requester")]
#[test_case(ALIAS, false; "its_assignee")]
fn commissions_list_by_their_requester(requester: &str, listed: bool) {
    let commissioning = Commissioning::new();
    let id = commissioning.request().commission.id;

    let reply = commissioning.rig.send(
        Method::GET,
        &format!("{COMMISSIONS_PATH}?requester={requester}"),
        None,
    );

    assert_eq!(reply.status, StatusCode::OK, "{}", reply.body);
    let page: CommissionList = serde_json::from_str(&reply.body).unwrap();
    let ids: Vec<_> = page.items.iter().map(|view| view.commission.id).collect();
    assert_eq!(ids, if listed { vec![id] } else { Vec::new() });
}

#[test]
fn a_rejected_commission_needs_a_reason_and_mails_its_requester() {
    let commissioning = Commissioning::new();
    let waiting = commissioning.request();
    let (id, revision) = (waiting.commission.id, waiting.commission.revision);

    let unexplained = commissioning.decide(REJECT_PATH, id, revision, None);
    let rejected = commissioning.decide(REJECT_PATH, id, revision, Some(REJECTION));

    assert_eq!(
        unexplained.status,
        StatusCode::BAD_REQUEST,
        "{}",
        unexplained.body
    );
    assert_eq!(reason(&unexplained), REASON_REQUIRED);
    assert_eq!(rejected.status, StatusCode::OK, "{}", rejected.body);
    let rejected: CommissionView = serde_json::from_str(&rejected.body).unwrap();
    assert_eq!(
        (
            rejected.commission.state,
            rejected.commission.reason.as_deref()
        ),
        (CommissionState::Declined, Some(REJECTION))
    );
    let mut outcome = String::new();
    eventually(NEVER_CLAIMED, || {
        commissioning.requester.claim().is_some_and(|claim| {
            outcome = format!("{:?}", claim.messages()[0]);
            claim.commit();
            true
        })
    });
    assert!(commissioning.requester.held().is_empty());
    assert!(
        outcome.contains(&id.to_string())
            && outcome.contains(CommissionState::Declined.as_str())
            && outcome.contains(REJECTION),
        "{outcome}"
    );
    assert_eq!(commissioning.awaiting(), None);
    assert_eq!(commissioning.failed(), None);
    assert!(commissioning.host.opens().is_empty());
}

#[test]
fn a_declined_commission_waits_in_the_inbox_until_the_owner_dismisses_it() {
    let commissioning = Commissioning::new();
    let waiting = commissioning.request();
    assert_eq!(inbox_summary(&commissioning.rig), totals(0, 1, 0, 0));
    let (id, revision) = (waiting.commission.id, waiting.commission.revision);
    commissioning.decide(APPROVE_PATH, id, revision, None);
    let woken = commissioning.host.session();
    eventually(NEVER_DELIVERED, || {
        woken.claim().is_some_and(|claim| {
            claim.commit();
            true
        })
    });
    block_on(woken.decline_commission(id, DECLINE_REASON)).unwrap();

    let failed = commissioning.failed().unwrap();
    assert_eq!(inbox_summary(&commissioning.rig), totals(0, 0, 1, 0));
    let unknown = commissioning.dismiss(UNKNOWN_COMMISSION);
    let dismissed = commissioning.dismiss(&id.to_string());
    let again = commissioning.dismiss(&id.to_string());

    assert_eq!(
        (
            failed.reason.as_deref(),
            failed.commission.map(|view| view.commission.id)
        ),
        (Some(DECLINE_REASON), Some(id))
    );
    assert_eq!(
        dismissed.status,
        StatusCode::NO_CONTENT,
        "{}",
        dismissed.body
    );
    for refused in [unknown, again] {
        assert_eq!(refused.status, StatusCode::NOT_FOUND, "{}", refused.body);
        assert_eq!(reason(&refused), COMMISSION_NOT_FOUND);
    }
    let listed = listed_inbox(&commissioning.rig);
    assert!(
        listed
            .items
            .iter()
            .all(|item| item.kind != ItemKind::CommissionFailed),
        "{listed:?}"
    );
    assert_eq!(listed.more, Unlisted::default());
    assert_eq!(inbox_summary(&commissioning.rig), totals(0, 0, 0, 0));
}

#[test]
fn the_owners_guidance_reaches_the_running_assignee_unscreened_and_refuses_what_it_cannot_send() {
    let commissioning = Commissioning::new();
    let waiting = commissioning.request();
    let id = waiting.commission.id;
    let early = commissioning.guide(id, GUIDANCE_TEXT, waiting.commission.revision);
    let approved = commissioning.decide(APPROVE_PATH, id, waiting.commission.revision, None);
    let approved: CommissionView = serde_json::from_str(&approved.body).unwrap();
    let woken = commissioning.host.session();
    eventually(NEVER_DELIVERED, || {
        woken.claim().is_some_and(|claim| {
            claim.commit();
            true
        })
    });
    let running = block_on(woken.accept_commission(id)).unwrap();
    assert!(running.revision > approved.commission.revision);

    let refused = [
        commissioning.guide(
            UNKNOWN_COMMISSION.parse().unwrap(),
            GUIDANCE_TEXT,
            running.revision,
        ),
        commissioning.guide(id, " ", running.revision),
        commissioning.guide(id, &"g".repeat(MAX_GUIDANCE_BYTES + 1), running.revision),
        commissioning.guide(id, GUIDANCE_TEXT, running.revision - 1),
        early,
    ];
    let guided = commissioning.guide(id, GUIDANCE_TEXT, running.revision);

    assert_eq!(
        refused
            .iter()
            .map(|reply| (reply.status, reason(reply)))
            .collect::<Vec<_>>(),
        [
            (StatusCode::NOT_FOUND, COMMISSION_NOT_FOUND.to_owned()),
            (StatusCode::BAD_REQUEST, TEXT_REQUIRED.to_owned()),
            (StatusCode::BAD_REQUEST, TOO_LARGE.to_owned()),
            (StatusCode::CONFLICT, REVISION_CONFLICT.to_owned()),
            (StatusCode::CONFLICT, WRONG_STATE.to_owned()),
        ]
    );
    assert_eq!(guided.status, StatusCode::OK, "{}", guided.body);
    let guided: Guided = serde_json::from_str(&guided.body).unwrap();
    assert_eq!(
        (
            guided.note.author,
            guided.note.body.as_str(),
            guided.downgraded
        ),
        (None, GUIDANCE_TEXT, false)
    );
    let mut origin = None;
    eventually(NEVER_DELIVERED, || {
        woken.claim().is_some_and(|claim| {
            origin = claim.messages()[0].peer_event.clone();
            claim.commit();
            true
        })
    });
    let origin = origin.unwrap();
    assert_eq!(origin.screening, None);
    assert_eq!(
        origin.commission.unwrap().guidance.as_deref(),
        Some(GuidanceFrom::Owner.as_str())
    );
}
