//! What the agents of a space may do with this machine's computers.

use std::future;
use std::time::Duration;

use caudra_agent::StoredSession;
use caudra_agent::tools::native::computer::wire::{AgentCall, AgentRequest, PROTOCOL_VERSION};
use caudra_computer::fake::{CannedExec, FakeBackend};
use caudra_computer::firewall::Policy;
use caudra_computer::registry::{UPDATE_CHECK, UPDATE_DIRECT, update_command};
use caudra_config::computers::ComputerNetwork;
use caudra_config::limits::Refusal;
use caudra_config::spaces::CallerSpace;
use caudra_storage::computers::ComputerStore;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::sessions::{SessionDatabase, SessionLease};
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
use http::StatusCode;
use serde_json::{Value, json};
use test_case::test_case;

use super::COMPUTERS_PATH;
use crate::ServeError;
use crate::client::Client;
use crate::instance::{read_record, record_path};
use crate::node::SELF_NODE;
use crate::test_server::TestServer;

const NAME: &str = "box";
const IMAGE: &str = "docker.io/library/debian:stable";
const SPACE: &str = "Release";
const MODEL: &str = "test-model";
const OWNER: &str = "test";
const WEBSITE: &str = "example.com";
const OS_ID: &[u8] = b"ubuntu\n";
const UPGRADE_LINE: &[u8] = b"Unpacking libc6\n";
const SKIPPED: &str = "skipped";
const WAIT: Duration = Duration::from_secs(30);

struct Rig {
    server: TestServer,
}

impl Rig {
    fn start() -> Self {
        Self {
            server: TestServer::start(),
        }
    }

    /// A new space next to General, held to `limits`.
    fn space(&self, limits: Value) -> SpaceId {
        let space = NewSpace {
            name: SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: serde_json::from_value(limits).unwrap(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&self.server.state_dir).unwrap();
        database.spaces().create(space, OWNER).unwrap().id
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

    /// The space computer [`NAME`] belongs to.
    fn home(&self) -> SpaceId {
        let store = ComputerStore::open(&self.server.state_dir).unwrap();
        let computer = store.get(NAME).unwrap().unwrap();
        store.space(computer.id).unwrap()
    }

    fn backend(&self) -> &FakeBackend {
        self.server.server.computers().fake_backend().unwrap()
    }
}

/// `request` as an agent outside any session sends it from `space`.
fn from_space(space: SpaceId, request: AgentRequest) -> AgentCall {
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

    assert_eq!(refused, Err(Refusal::Gone.to_string()));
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

fn denying(policy: Policy) -> Policy {
    Policy {
        denied_hosts: vec![WEBSITE.to_owned()],
        ..policy
    }
}

#[test_case(false, None, Some(denying(Policy::internet())) ; "an_agents_computer")]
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
    for (script, printed) in [(UPDATE_CHECK, OS_ID), (UPDATE_DIRECT, UPGRADE_LINE)] {
        rig.backend().on_exec(
            update_command(script),
            CannedExec {
                stdout: printed.to_vec(),
                stderr: Vec::new(),
                code: 0,
                hangs: false,
                chunk: None,
            },
        );
    }
    let answered = |request| rig.answer(from_space(space, request)).unwrap();
    answered(create(None));
    let names = vec![NAME.to_owned()];

    let plan = answered(AgentRequest::UpdatePlan {
        names: names.clone(),
    });
    let ended = answered(AgentRequest::Update {
        names,
        restart_followers: false,
        plan: Some(serde_json::from_value(plan).unwrap()),
        wait_sec: None,
    });

    assert_eq!(ended["items"][0]["result"]["result"], SKIPPED);
}
