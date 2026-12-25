//! `_caudra/agent/open` from the hub's agent host: one conversation per
//! agent, opened once however often it is asked, fenced by generation, and
//! never prompted.

use std::path::Path;
use std::sync::Arc;

use caudra_agent::tools::test_support::GUARDED_TOOL_NAME;
use caudra_agent::{StoredSession, projects};
use caudra_providers::{ContentBlock, Message};
use caudra_storage::StateDir;
use caudra_storage::id::{AgentId, SessionId};
use caudra_storage::mail_journal::{MailJournal, WokenAgent};
use caudra_storage::project_registry::DecidedBy;
use caudra_storage::sessions::{SessionDatabase, StoredOpenRun};
use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
use serde_json::{Value, json};
use tempfile::tempdir;
use test_case::test_case;

use super::methods::{SESSION_LOAD, SESSION_RESUME, SESSION_SET_CONFIG_OPTION};
use super::{Client, FRAME_TIMEOUT, Host, Reply, Script, isolated, params, script_for};
use crate::agent_open::{
    AGENT_OPEN, FOLDER_NOT_OPEN, NOT_THIS_AGENT, STALE_GENERATION, UNATTESTED_CONTROLLER,
    UNTRUSTED_CONNECTION,
};
use crate::methods::MODEL_CONFIG_ID;
use crate::ownership::TABS_OPEN_NO_AGENTS;
use crate::test_support::{OFFLINE_SPEC, SELECTED_SPEC, client_space, history_items};

const PROJECT: &str = "agents";
const CONTROLLER: &str = "mail:deployer";
const UNPREFIXED_CONTROLLER: &str = "deployer";
const BLANK_SENDER: &str = "mail: ";
const OLDER_GENERATION: u64 = 1;
const GENERATION: u64 = 2;
const NEWER_GENERATION: u64 = 3;
const ALIAS: &str = "builder";
const PROMPT: &str = "Ship it.";
const REPLY: &str = "Shipped.";
const TOOL_ID: &str = "toolu_guarded";
const SPACE: &str = "Release";
const ACTOR: &str = "test";

/// One agent's conversation, as its hub's agent host names them.
struct Agent {
    id: AgentId,
    conversation: SessionId,
}

impl Agent {
    fn new() -> Self {
        Self {
            id: AgentId::generate(),
            conversation: SessionId::generate(),
        }
    }

    fn params(&self, generation: u64, cwd: &Path) -> Value {
        json!({
            "agentId": self.id.to_string(),
            "conversationId": self.conversation.to_string(),
            "generation": generation,
            "revision": {"cwd": cwd},
        })
    }

    fn open(&self, client: &mut Client, generation: u64, cwd: &Path) -> Value {
        let id = client.request(AGENT_OPEN, self.params(generation, cwd));
        client.response(id)
    }

    /// Wakes the agent, which is held to `limits` from then on.
    fn wake_with(&self, client: &mut Client, generation: u64, cwd: &Path, limits: Value) {
        let mut open = self.params(generation, cwd);
        open["revision"]["limits"] = limits;
        let id = client.request(AGENT_OPEN, open);
        let opened = client.response(id);
        assert_eq!(opened["result"]["generation"], generation, "{opened}");
    }

    /// The conversation an open answered, and whether it ran or was stored before.
    fn opened(&self, response: &Value) -> bool {
        let result = &response["result"];
        assert_eq!(
            result["sessionId"],
            self.conversation.to_string(),
            "{response}"
        );
        assert_eq!(result["generation"], GENERATION, "{response}");
        result["resumed"].as_bool().unwrap()
    }
}

fn refusal(response: &Value) -> &str {
    response["error"]["message"].as_str().unwrap_or_default()
}

fn without_the_guarded_tool() -> Value {
    json!({"tools": {"except": [GUARDED_TOOL_NAME]}})
}

/// Checks that the call in the turn `script` plays, a call of the guarded tool
/// and a reply, was refused under the limits of the agent `name`.
fn assert_tool_blocked(script: &Script, name: &str) {
    let [_, after_the_call] = [(); 2].map(|()| script.sent.recv_timeout(FRAME_TIMEOUT).unwrap());
    let told = after_the_call
        .iter()
        .flat_map(|message| &message.content)
        .find_map(|block| match block {
            ContentBlock::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        });
    let blocked = format!("The agent \"{name}\" blocks the tool {GUARDED_TOOL_NAME}");
    assert!(told.is_some_and(|told| told.contains(&blocked)), "{told:?}");
}

#[test]
fn concurrent_opens_of_one_conversation_answer_it_once_without_prompting_it() {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, script) = client.project(PROJECT);
        let agent = Agent::new();

        let first = client.request(AGENT_OPEN, agent.params(GENERATION, &cwd));
        let retried = client.request(AGENT_OPEN, agent.params(GENERATION, &cwd));
        let resumed: Vec<_> = client
            .responses(&[first, retried])
            .iter()
            .map(|response| agent.opened(response))
            .collect();

        assert_eq!(resumed, [false, true]);
        assert!(agent.opened(&agent.open(&mut client, GENERATION, &cwd)));
        assert!(
            script.requests.is_empty(),
            "an open never prompts its agent"
        );
    });
}

#[test]
fn an_open_after_a_restart_resumes_the_conversation_it_created() {
    isolated(|| {
        let agent = Agent::new();
        let host = Host::start();
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, _script) = client.project(PROJECT);
        assert!(!agent.opened(&agent.open(&mut client, GENERATION, &cwd)));
        let _projects = Arc::clone(&host.projects);
        drop(client);
        host.shutdown();

        let host = Host::start();
        let _script = script_for(&host.models, &cwd);
        let mut client = host.connect_agent_host(CONTROLLER);

        assert!(agent.opened(&agent.open(&mut client, GENERATION, &cwd)));
    });
}

/// The user moved the conversation on this machine, and its hub still asks for
/// the space it had before.
#[test]
fn a_stored_conversation_opens_in_the_space_it_is_in() {
    isolated(|| {
        let agent = Agent::new();
        let host = Host::start();
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, _script) = client.project(PROJECT);
        let mut database = SessionDatabase::open_state(&StateDir::resolve().unwrap()).unwrap();
        let space = NewSpace {
            name: SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Default::default(),
            default_mode: None,
        };
        let space = database.spaces().create(space, ACTOR).unwrap().id;
        let mut moved = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
        moved.id = agent.conversation;
        moved.set_space(Some(space));
        database.save(&moved, None).unwrap();

        assert!(agent.opened(&agent.open(&mut client, GENERATION, &cwd)));

        let stored = database.spaces().session_space(moved.id).unwrap();
        assert_eq!(stored, Some(space));
    });
}

/// Whoever wrote to the agent reads why it did not open, and gets no name of
/// another space from it.
#[test_case(DecidedBy::Operator; "of_another_space")]
#[test_case(DecidedBy::Auto; "that_looks_like_one_of_another_space")]
fn an_agent_opens_in_no_folder(decided_by: DecidedBy) {
    isolated(|| {
        let agent = Agent::new();
        let host = Host::start();
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, _script) = client.project(PROJECT);
        let state = StateDir::resolve().unwrap();
        client_space(&state, &cwd);
        let folder = projects::status(&state, &cwd).unwrap().unwrap();
        let project = folder.decision.project.unwrap();
        projects::bind(&state, &cwd, project, decided_by).unwrap();

        let refused = agent.open(&mut client, GENERATION, &cwd);

        assert_eq!(refused["error"]["data"], FOLDER_NOT_OPEN, "{refused}");
    });
}

#[test]
fn an_agent_is_held_to_its_limits_however_its_conversation_opens() {
    isolated(|| {
        let agent = Agent::new();
        let conversation = json!(agent.conversation.to_string());
        let limits = json!({"models": {"chat": {"except": [OFFLINE_SPEC]}}});
        let blocked = format!("The agent \"{}\" blocks the model {OFFLINE_SPEC}", agent.id);
        let project = tempdir().unwrap();
        let by_hand = [None, None, Some(SESSION_LOAD), Some(SESSION_RESUME)];
        for how in by_hand {
            let host = Host::start();
            let _script = script_for(&host.models, project.path());
            let mut client = match how {
                Some(method) => {
                    let mut client = host.connect();
                    client.reopen(method, &conversation, project.path());
                    client
                }
                None => {
                    let mut client = host.connect_agent_host(CONTROLLER);
                    agent.wake_with(&mut client, GENERATION, project.path(), limits.clone());
                    client
                }
            };

            let picked = client.request(
                SESSION_SET_CONFIG_OPTION,
                json!({
                    "sessionId": conversation,
                    "configId": MODEL_CONFIG_ID,
                    "value": OFFLINE_SPEC,
                }),
            );

            assert_eq!(refusal(&client.response(picked)), blocked, "{how:?}");
            drop(client);
            host.shutdown();
        }
    });
}

#[test]
fn a_wake_holds_a_running_conversation_to_new_limits() {
    isolated(|| {
        let agent = Agent::new();
        let host = Host::start();
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, script) = client.project(PROJECT);
        agent.open(&mut client, GENERATION, &cwd);

        agent.wake_with(
            &mut client,
            NEWER_GENERATION,
            &cwd,
            without_the_guarded_tool(),
        );
        script.reply(Reply::Tool { id: TOOL_ID });
        script.reply(Reply::Text(REPLY));
        client.prompt(&json!(agent.conversation.to_string()), PROMPT);

        assert_tool_blocked(&script, &agent.id.to_string());
    });
}

#[test]
fn a_turn_that_resumes_after_a_restart_is_held_to_the_limits_of_its_agent() {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect();
        let (cwd, script) = client.project(PROJECT);
        let agent = Agent::new();
        let storage = StateDir::resolve().unwrap();
        let mut cut_off = StoredSession::new(SELECTED_SPEC, cwd.to_str().unwrap());
        cut_off.id = agent.conversation;
        cut_off.replace_messages(history_items(&[Message::user(PROMPT.into())]));
        cut_off.meta.open_run = Some(StoredOpenRun::start(None, false, 0));
        cut_off.save(&storage).unwrap();
        let woken = WokenAgent {
            id: &agent.id,
            generation: GENERATION,
            name: ALIAS,
            space: GENERAL,
            limits: &serde_json::from_value(without_the_guarded_tool()).unwrap(),
        };
        MailJournal::open(&storage)
            .and_then(|mut journal| journal.bind_session(&woken, &agent.conversation, 0))
            .unwrap();

        script.reply(Reply::Tool { id: TOOL_ID });
        script.reply(Reply::Text(REPLY));
        client.load(&json!(agent.conversation.to_string()), &cwd);

        assert_tool_blocked(&script, ALIAS);
    });
}

#[test_case(true; "the_conversation_it_holds")]
#[test_case(false; "another_conversation")]
fn an_open_under_an_older_generation_is_fenced(same_conversation: bool) {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, _script) = client.project(PROJECT);
        let agent = Agent::new();
        assert!(!agent.opened(&agent.open(&mut client, GENERATION, &cwd)));
        let older = Agent {
            id: agent.id,
            conversation: if same_conversation {
                agent.conversation
            } else {
                SessionId::generate()
            },
        };

        let fenced = older.open(&mut client, OLDER_GENERATION, &cwd);

        assert_eq!(refusal(&fenced), STALE_GENERATION, "{fenced}");
    });
}

#[test]
fn a_running_conversation_opens_as_no_other_agent() {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, _script) = client.project(PROJECT);
        let agent = Agent::new();
        agent.open(&mut client, GENERATION, &cwd);
        let impostor = Agent {
            id: AgentId::generate(),
            conversation: agent.conversation,
        };

        let refused = impostor.open(&mut client, GENERATION, &cwd);

        assert_eq!(refusal(&refused), NOT_THIS_AGENT, "{refused}");
    });
}

#[test_case(None; "a_plain_client")]
#[test_case(Some(CONTROLLER); "a_hub_client_holding_a_controller")]
fn only_the_agent_host_opens_an_agent(controller: Option<&str>) {
    isolated(|| {
        let host = Host::start();
        let mut client = match controller {
            Some(controller) => host.connect_held_by(controller),
            None => host.connect(),
        };
        let (cwd, _script) = client.project(PROJECT);

        let refused = Agent::new().open(&mut client, GENERATION, &cwd);

        assert_eq!(refusal(&refused), UNTRUSTED_CONNECTION, "{refused}");
    });
}

#[test_case(UNPREFIXED_CONTROLLER; "a_controller_not_naming_mail")]
#[test_case(BLANK_SENDER; "a_blank_sender")]
fn an_agent_host_names_the_sender_it_controls_for(controller: &str) {
    isolated(|| {
        let host = Host::start();
        let mut client = host.connect_agent_host(controller);
        let (cwd, _script) = client.project(PROJECT);

        let refused = Agent::new().open(&mut client, GENERATION, &cwd);

        assert_eq!(refusal(&refused), UNATTESTED_CONTROLLER, "{refused}");
    });
}

#[test]
fn a_terminals_tabs_host_opens_no_agent() {
    isolated(|| {
        let host = Host::tabs_on(|models| params(SELECTED_SPEC, models));
        let mut client = host.connect_agent_host(CONTROLLER);
        let (cwd, _script) = client.project(PROJECT);

        let refused = Agent::new().open(&mut client, GENERATION, &cwd);

        assert_eq!(refusal(&refused), TABS_OPEN_NO_AGENTS, "{refused}");
    });
}
