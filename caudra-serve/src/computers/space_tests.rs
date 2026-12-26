//! What the agents of a space may do with this machine's computers.

use std::future;
use std::time::Duration;

use caudra_agent::StoredSession;
use caudra_agent::tools::native::computer::wire::{AgentCall, AgentRequest, PROTOCOL_VERSION};
use caudra_browser::codrive::RunEvent;
use caudra_computer::fake::{CannedExec, FakeBackend};
use caudra_computer::firewall::Policy;
use caudra_computer::registry::{
    AGENT_CREATOR, NO_ROOM, UPDATE_CHECK, UPDATE_DIRECT, update_command,
};
use caudra_config::computers::{ComputerNetwork, ComputersConfig};
use caudra_config::spaces::{CallerSpace, SpaceContext};
use caudra_storage::computers::ComputerStore;
use caudra_storage::id::{ComputerId, SessionId, SpaceId};
use caudra_storage::sessions::{SessionDatabase, SessionLease};
use caudra_storage::spaces::{Access, GENERAL, ItemKind};
use http::StatusCode;
use serde_json::{Value, json};
use test_case::test_case;

use super::COMPUTERS_PATH;
use super::asker::{Asker, READ_SHARE};
use super::updates::UNKNOWN_JOB;
use crate::auth::UNKNOWN_SPACE;
use crate::client::Client;
use crate::instance::{read_record, record_path};
use crate::node::SELF_NODE;
use crate::terminal::{TerminalId, TerminalRefusal};
use crate::test_server::TestServer;
use crate::{Access as ServerAccess, ServeError};

const NAME: &str = "box";
const OTHER_NAME: &str = "spare";
const FILE: &str = "/tmp/notes";
/// What a space may do with a computer it may only read.
const READS: [&str; 13] = [
    "get",
    "read",
    "download",
    "screen",
    "since",
    "describe",
    "screenshot",
    "clipboard",
    "observe",
    "wait_for",
    "desktop",
    "await_control",
    "update_plan",
];
const IMAGE: &str = "docker.io/library/debian:stable";
const SPACE: &str = "Release";
const MODEL: &str = "test-model";
const OWNER: &str = "test";
const WEBSITE: &str = "example.com";
const OS_ID: &[u8] = b"ubuntu\n";
const UPGRADE_LINE: &[u8] = b"Unpacking libc6\n";
const SKIPPED: &str = "skipped";
const WAIT: Duration = Duration::from_secs(30);
const RUN: &str = "run";
const GOAL: &str = "File the report";
const LEASE: u64 = 7;

struct Rig {
    server: TestServer,
}

impl Rig {
    fn start() -> Self {
        Self {
            server: TestServer::start(),
        }
    }

    /// A server that runs one computer at a time.
    fn crowded() -> Self {
        let computers = ComputersConfig {
            max_running: 1,
            ..ComputersConfig::default()
        };
        Self {
            server: TestServer::start_with_access(ServerAccess {
                computers,
                ..ServerAccess::default()
            }),
        }
    }

    /// A new space next to General, held to `limits`.
    fn space(&self, limits: Value) -> SpaceId {
        let limits = serde_json::from_value(limits).unwrap();
        let database = SessionDatabase::open_state(&self.server.state_dir).unwrap();
        let spaces = database.spaces();
        let space = spaces.made(SPACE);
        spaces.changed(space, |space| space.limits = limits);
        space
    }

    /// The space of an agent that asks: a new one, or General without spaces to keep apart.
    fn asking(&self, divided: bool) -> SpaceId {
        match divided {
            true => self.space(json!({})),
            false => GENERAL,
        }
    }

    /// The ID of a session stored under `space`.
    fn stored(&self, space: SpaceId) -> String {
        let mut session = StoredSession::new(MODEL, env!("CARGO_MANIFEST_DIR"));
        session.set_space(Some(space));
        session.save(&self.server.state_dir).unwrap();
        session.id.to_string()
    }

    /// `call` as a session this server hosts sends it.
    fn answer(&self, call: AgentCall) -> Result<Value, String> {
        self.server
            .block_on(self.server.server.sessions_reach().call(call))
            .into()
    }

    /// `request` as the agent of stored session `session` sends it.
    fn by(&self, session: &str, request: AgentRequest) -> Result<Value, String> {
        self.answer(AgentCall {
            session: Some(session.to_owned()),
            ..from_space(GENERAL, request)
        })
    }

    fn id(&self) -> ComputerId {
        let store = ComputerStore::open(&self.server.state_dir).unwrap();
        store.get(NAME).unwrap().unwrap().id
    }

    /// The space computer [`NAME`] belongs to.
    fn home(&self) -> SpaceId {
        let store = ComputerStore::open(&self.server.state_dir).unwrap();
        store.space(self.id()).unwrap()
    }

    /// Shares computer [`NAME`] with General for `access`, or no longer.
    fn share(&self, access: Option<Access>) {
        let computer = self.id().to_string();
        let database = SessionDatabase::open_state(&self.server.state_dir).unwrap();
        database
            .spaces()
            .share(ItemKind::Computer, &computer, GENERAL, access, OWNER)
            .unwrap();
    }

    /// Creates computer [`NAME`] with an open terminal in a space of its own, for which General
    /// has `access`: a session of its space, one of General, and the terminal.
    fn lent(&self, access: Option<Access>) -> (String, String, u64) {
        let owner = self.stored(self.space(json!({})));
        self.by(&owner, create(None)).unwrap();
        self.share(access);
        let terminal = self.terminal(&owner);
        (owner, self.stored(GENERAL), terminal)
    }

    fn terminal(&self, session: &str) -> u64 {
        let opened = self.by(session, on_the_computer("terminal", 0).unwrap());
        opened.unwrap()["terminal"].as_u64().unwrap()
    }

    /// Lets the package updates of every computer run.
    fn upgradable(&self) {
        for (script, printed) in [(UPDATE_CHECK, OS_ID), (UPDATE_DIRECT, UPGRADE_LINE)] {
            let canned = CannedExec {
                stdout: printed.to_vec(),
                ..CannedExec::default()
            };
            self.backend().on_exec(update_command(script), canned);
        }
    }

    fn backend(&self) -> &FakeBackend {
        self.server.server.computers().fake_backend().unwrap()
    }
}

/// `request` as an agent outside any session sends it from `space`.
pub(crate) fn from_space(space: SpaceId, request: AgentRequest) -> AgentCall {
    AgentCall {
        version: PROTOCOL_VERSION,
        session: None,
        space: CallerSpace {
            space,
            websites: Vec::new(),
        },
        user: false,
        computer: None,
        boot: None,
        review: None,
        control: None,
        lease: None,
        node: None,
        apps: None,
        request,
    }
}

fn create(network: Option<ComputerNetwork>) -> AgentRequest {
    AgentRequest::Create {
        name: NAME.to_owned(),
        image: IMAGE.to_owned(),
        cpus: None,
        memory_mib: None,
        disk_gib: None,
        network,
        restrict_admin: false,
    }
}

fn create_other() -> AgentRequest {
    let mut other = create(None);
    if let AgentRequest::Create { name, .. } = &mut other {
        *name = OTHER_NAME.to_owned();
    }
    other
}

/// The ended update of computer [`NAME`] that an agent runs through `ask`, as it was planned.
fn updated(ask: impl Fn(AgentRequest) -> Result<Value, String>) -> Value {
    let plan = ask(on_the_computer("update_plan", 0).unwrap()).unwrap();
    let update = AgentRequest::Update {
        names: vec![NAME.to_owned()],
        restart_followers: false,
        plan: Some(serde_json::from_value(plan).unwrap()),
        wait_sec: None,
    };
    ask(update).unwrap()
}

/// Every action the wire knows, in its order.
fn actions() -> Vec<String> {
    let unnamed = serde_json::from_value::<AgentRequest>(json!({"action": ""}));
    let known = unnamed.unwrap_err().to_string();
    let quoted = known.split('`').skip(3).step_by(2);
    quoted.map(str::to_owned).collect()
}

/// `action` on computer [`NAME`] or its `terminal`, `None` for one that names no computer that
/// exists.
fn on_the_computer(action: &str, terminal: u64) -> Option<AgentRequest> {
    let mut request = match action {
        "images" | "published" | "private" | "templates" | "launches" | "firewall" | "list"
        | "create" | "update_status" | "updates" | "transfer_status" | "transfer_cancel"
        | "template_mirrors" => return None,
        "get" | "start" | "stop" | "remove" | "terminal" | "screenshot" | "clipboard"
        | "observe" | "desktop" | "handoff" | "forget_wait" => json!({"name": NAME}),
        "exec" => json!({"name": NAME, "command": "true"}),
        "read" | "download" => json!({"name": NAME, "path": FILE}),
        "write" => json!({"name": NAME, "path": FILE, "text": ""}),
        "upload" => json!({"name": NAME, "path": FILE, "data": ""}),
        "screen" | "since" | "close" | "describe" => json!({"terminal": terminal}),
        "send" => json!({"terminal": terminal, "keys": "x"}),
        "resize" => json!({"terminal": terminal, "cols": 80, "rows": 24}),
        "click" | "double_click" | "move" | "scroll" => {
            json!({"name": NAME, "x": 1, "y": 1, "screenshot_id": "seen"})
        }
        "drag" => {
            json!({"name": NAME, "x": 1, "y": 1, "to_x": 2, "to_y": 2, "screenshot_id": "seen"})
        }
        "type" => json!({"name": NAME, "text": "x"}),
        "key" => json!({"name": NAME, "keys": "Return"}),
        "preview" => json!({"request": {"action": "type", "name": NAME, "text": "x"}}),
        "act" => json!({"name": NAME, "observation": "seen", "element": "e1", "op": "click"}),
        "wait_for" => json!({"name": NAME, "role": "button", "label": "OK", "timeout_sec": 0}),
        "drive" => json!({"name": NAME, "event": {"kind": "end", "run": RUN}}),
        "await_hand_back" => json!({"name": NAME, "hold": 1}),
        "await_control" => json!({"name": NAME, "control": 1}),
        "update_plan" | "update" => json!({"names": [NAME]}),
        "transfer_plan" => {
            json!({"names": [NAME], "to": SELF_NODE, "mode": "copy", "template_mode": null})
        }
        "transfer" => {
            json!({"names": [NAME], "to": SELF_NODE, "mode": "copy", "template_mode": null, "plan": null})
        }
        _ => panic!("say how `{action}` names a computer"),
    };
    request["action"] = action.into();
    Some(serde_json::from_value(request).unwrap())
}

/// The answers are compared with the ones once the computer is really gone.
#[test]
fn hidden_targets_equal_missing() {
    let rig = Rig::start();
    let (owner, outsider, terminal) = rig.lent(None);
    let answers = || -> Vec<_> {
        let asked = |action: String| {
            let request = on_the_computer(&action, terminal)?;
            Some((action, rig.by(&outsider, request)))
        };
        actions().into_iter().filter_map(asked).collect()
    };

    let hidden = answers();
    let remove = AgentRequest::Remove {
        name: NAME.to_owned(),
        stop: true,
    };
    rig.by(&owner, remove).unwrap();

    assert!(hidden.iter().all(|(_, answer)| answer.is_err()));
    assert_eq!(hidden, answers());
}

#[test]
fn a_list_leaves_out_what_the_space_does_not_see() {
    let rig = Rig::start();
    let (owner, outsider, _) = rig.lent(None);
    let listed = |session| rig.by(session, AgentRequest::List).unwrap();

    assert_eq!(listed(&outsider), json!([]));
    assert_eq!(listed(&owner)[0]["name"], NAME);
}

#[test]
fn a_computer_made_during_a_call_is_hidden_from_it() {
    let rig = Rig::start();
    let space = rig.space(json!({}));
    let asker = Asker {
        user: false,
        session: None,
        space: SpaceContext::enter(&rig.server.state_dir, None, GENERAL).unwrap(),
    };

    rig.answer(from_space(space, create(None))).unwrap();

    assert!(!asker.sees(rig.id()));
}

#[test]
fn read_share_cannot_mutate() {
    let rig = Rig::start();
    let (_, reader, terminal) = rig.lent(Some(Access::Read));

    let allowed: Vec<_> = actions()
        .into_iter()
        .filter(|action| {
            on_the_computer(action, terminal)
                .is_some_and(|request| rig.by(&reader, request) != Err(READ_SHARE.to_owned()))
        })
        .collect();

    assert_eq!(allowed, READS);
    let attach = AgentRequest::Terminal {
        name: NAME.to_owned(),
        terminal: Some(terminal),
    };
    rig.by(&reader, attach).unwrap();
}

#[test]
fn a_shared_computer_tells_nothing_of_the_session_that_made_it() {
    let rig = Rig::start();
    let (owner, reader, terminal) = rig.lent(Some(Access::Read));
    let described = |session| {
        let described = rig.by(session, AgentRequest::Describe { terminal });
        let described = described.unwrap();
        (
            described["computer"]["created_by"].clone(),
            described["opener"].clone(),
        )
    };

    assert_eq!(described(&reader), (AGENT_CREATOR.into(), Value::Null));
    assert_eq!(described(&owner), (owner.clone().into(), owner.into()));
}

#[test]
fn unshare_revokes_terminal_and_jobs() {
    let rig = Rig::start();
    let (_, borrower, _) = rig.lent(Some(Access::Use));
    rig.upgradable();
    let job = updated(|request| rig.by(&borrower, request))["job"]
        .as_u64()
        .unwrap();
    let terminal = rig.terminal(&borrower);
    let screen = || rig.by(&borrower, AgentRequest::Screen { terminal });
    let status = || {
        let request = AgentRequest::UpdateStatus {
            job,
            wait_sec: None,
        };
        rig.by(&borrower, request)
    };
    screen().unwrap();
    status().unwrap();

    rig.share(None);

    let unknown = TerminalRefusal::Unknown(TerminalId::from(terminal));
    assert_eq!(screen(), Err(unknown.to_string()));
    assert_eq!(status(), Err(UNKNOWN_JOB.to_owned()));
}

#[test_case(None ; "no_longer_shared")]
#[test_case(Some(Access::Read) ; "only_to_read")]
fn a_session_stops_waiting_for_a_computer_it_may_no_longer_use(access: Option<Access>) {
    let rig = Rig::start();
    let (_, borrower, _) = rig.lent(Some(Access::Use));
    let controls = rig.server.server.computers().desktops().controls();
    controls.handoff(rig.id(), &borrower, None, None).unwrap();
    rig.share(access);

    rig.by(&borrower, on_the_computer("forget_wait", 0).unwrap())
        .unwrap();

    assert!(controls.holds().borrow().is_empty());
}

#[test_case(None ; "no_longer_shared")]
#[test_case(Some(Access::Read) ; "only_to_read")]
fn a_session_ends_its_run_on_a_computer_it_may_no_longer_use(access: Option<Access>) {
    let rig = Rig::start();
    let (_, borrower, _) = rig.lent(Some(Access::Use));
    let codrives = rig.server.server.computers().codrives();
    let start = RunEvent::Start {
        run: RUN.to_owned(),
        goal: GOAL.to_owned(),
    };
    codrives
        .on_run(rig.id(), Some(borrower.clone()), Some(LEASE), start)
        .unwrap();
    rig.share(access);

    rig.answer(AgentCall {
        session: Some(borrower),
        lease: Some(LEASE),
        ..from_space(GENERAL, on_the_computer("drive", 0).unwrap())
    })
    .unwrap();

    assert!(!codrives.driven(rig.id()));
}

/// Without spaces to keep apart, the refusal still names what runs.
#[test_case(false ; "without_spaces")]
#[test_case(true ; "with_spaces")]
fn capacity_is_anonymous(divided: bool) {
    let rig = Rig::crowded();
    rig.answer(from_space(GENERAL, create(None))).unwrap();
    let asking = rig.asking(divided);

    let refused = rig.answer(from_space(asking, create_other())).unwrap_err();

    let (names, anonymous) = (refused.contains(NAME), refused == NO_ROOM);
    assert_eq!((names, anonymous), (!divided, divided), "{refused}");
}

/// The stopped computer has to start for its update.
#[test_case(false ; "without_spaces")]
#[test_case(true ; "with_spaces")]
fn an_update_without_room_is_anonymous(divided: bool) {
    let rig = Rig::crowded();
    let asking = rig.asking(divided);
    let asked = |request| rig.answer(from_space(asking, request));
    asked(create(None)).unwrap();
    asked(on_the_computer("stop", 0).unwrap()).unwrap();
    rig.answer(from_space(GENERAL, create_other())).unwrap();

    let ended = updated(asked);

    let failed = ended["items"][0]["result"]["error"].as_str().unwrap();
    let (names, anonymous) = (failed.contains(OTHER_NAME), failed == NO_ROOM);
    assert_eq!((names, anonymous), (!divided, divided), "{failed}");
}

/// The plan names the computer, which stays because it is on that machine already.
#[test]
fn an_agent_plans_the_transfer_of_a_computer_its_space_may_use() {
    let rig = Rig::start();
    let (owner, borrower, _) = rig.lent(Some(Access::Use));

    for session in [owner, borrower] {
        let plan = rig.by(&session, on_the_computer("transfer_plan", 0).unwrap());
        assert_eq!(plan.unwrap()["skipped"][0]["name"], NAME);
    }
}

/// Until this machine hears of the space, the computer counts as General's here.
#[test_case(false, Some(Access::Home) ; "in_general_there")]
#[test_case(true, None ; "outside_general_there")]
fn an_agent_sees_no_linked_computer_of_a_space_unknown_here(
    outside: bool,
    expected: Option<Access>,
) {
    let rig = Rig::start();
    let agent = Asker {
        user: false,
        session: None,
        space: SpaceContext::enter(&rig.server.state_dir, None, GENERAL).unwrap(),
    };
    let access = |asker: &Asker| {
        asker
            .linked_access(ComputerId::generate(), outside)
            .unwrap()
    };

    assert_eq!(access(&agent), expected);
    assert_eq!(access(&Asker::the_user()), Some(Access::Home));
}

#[test_case(true ; "a_stored_session")]
#[test_case(false ; "a_session_never_saved")]
fn stored_space_beats_claim(stored: bool) {
    let rig = Rig::start();
    let space = rig.space(json!({}));
    let (session, claimed) = match stored {
        true => (rig.stored(space), GENERAL),
        false => (SessionId::generate().to_string(), space),
    };

    rig.answer(AgentCall {
        session: Some(session),
        ..from_space(claimed, create(None))
    })
    .unwrap();

    assert_eq!(rig.home(), space);
}

#[test]
fn a_call_from_an_unknown_space_is_refused() {
    let rig = Rig::start();

    let refused = rig.answer(from_space(SpaceId::generate(), AgentRequest::List));

    assert_eq!(refused, Err(UNKNOWN_SPACE.to_owned()));
}

#[test]
fn proven_session_never_owner() {
    let rig = Rig::start();
    let space = rig.space(json!({}));
    let session = rig.stored(space);

    let created = rig.answer(AgentCall {
        session: Some(session.clone()),
        user: true,
        ..from_space(space, create(None))
    });

    assert_eq!(created.unwrap()["created_by"], session);
    assert_eq!(rig.home(), space);
}

/// The test process holds the lease of the session, as the Caudra process that runs it does.
#[test_case(false, StatusCode::UNPROCESSABLE_ENTITY ; "without_spaces")]
#[test_case(true, StatusCode::FORBIDDEN ; "with_spaces")]
fn a_session_calls_the_routes_of_the_user(divided: bool, expected: StatusCode) {
    let rig = Rig {
        server: TestServer::start_claimed(),
    };
    if divided {
        rig.space(json!({}));
    }
    let session = SessionId::generate();
    let _lease = SessionLease::acquire(&rig.server.state_dir, session).unwrap();
    let record = read_record(&record_path(&rig.server.state_dir)).unwrap();

    let refused = Client::new().unwrap().agent_call::<Value>(
        &record.unwrap(),
        SELF_NODE,
        COMPUTERS_PATH,
        &json!({}),
        Some(&session.to_string()),
        WAIT,
        future::pending(),
    );

    let Err(ServeError::Refused { status, .. }) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(status, expected);
}

#[test_case(false, None, Some(Policy::internet().denying([WEBSITE])) ; "an_agents_computer")]
#[test_case(false, Some(ComputerNetwork::None), None ; "one_without_a_network")]
#[test_case(true, None, Some(Policy::internet()) ; "the_users_own")]
fn a_new_computer_takes_the_websites_of_its_space(
    user: bool,
    network: Option<ComputerNetwork>,
    expected: Option<Policy>,
) {
    let rig = Rig::start();
    let space = rig.space(json!({"websites": {"except": [WEBSITE]}}));

    rig.answer(AgentCall {
        user,
        ..from_space(space, create(network))
    })
    .unwrap();

    assert_eq!(rig.backend().enforced_policy(NAME), expected);
}

#[test]
fn an_agents_update_opens_no_mirrors_its_space_blocks() {
    let rig = Rig::start();
    let space = rig.space(json!({"websites": {"only": [WEBSITE]}}));
    rig.upgradable();
    let asked = |request| rig.answer(from_space(space, request));
    asked(create(None)).unwrap();

    let ended = updated(asked);

    assert_eq!(ended["items"][0]["result"]["result"], SKIPPED);
}
