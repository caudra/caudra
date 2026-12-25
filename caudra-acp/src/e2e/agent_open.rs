//! `_caudra/agent/open` from the hub's agent host: one conversation per
//! agent, opened once however often it is asked, fenced by generation, and
//! never prompted.

use std::path::Path;
use std::sync::Arc;

use caudra_storage::id::{AgentId, SessionId};
use serde_json::{Value, json};
use tempfile::tempdir;
use test_case::test_case;

use super::methods::SESSION_SET_CONFIG_OPTION;
use super::{Client, Host, isolated, params, script_for};
use crate::agent_open::{
    AGENT_OPEN, NOT_THIS_AGENT, STALE_GENERATION, UNATTESTED_CONTROLLER, UNTRUSTED_CONNECTION,
};
use crate::methods::MODEL_CONFIG_ID;
use crate::ownership::TABS_OPEN_NO_AGENTS;
use crate::test_support::{OFFLINE_SPEC, SELECTED_SPEC};

const PROJECT: &str = "agents";
const CONTROLLER: &str = "mail:deployer";
const UNPREFIXED_CONTROLLER: &str = "deployer";
const BLANK_SENDER: &str = "mail: ";
const OLDER_GENERATION: u64 = 1;
const GENERATION: u64 = 2;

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

#[test]
fn an_agent_is_held_to_its_limits_however_its_conversation_opens() {
    isolated(|| {
        let agent = Agent::new();
        let project = tempdir().unwrap();
        for resumed in [false, true] {
            let host = Host::start();
            let _script = script_for(&host.models, project.path());
            let mut client = host.connect_agent_host(CONTROLLER);
            let mut open = agent.params(GENERATION, project.path());
            open["revision"]["limits"] = json!({"models": {"chat": {"except": [OFFLINE_SPEC]}}});
            let id = client.request(AGENT_OPEN, open);
            assert_eq!(agent.opened(&client.response(id)), resumed);

            let id = client.request(
                SESSION_SET_CONFIG_OPTION,
                json!({
                    "sessionId": agent.conversation.to_string(),
                    "configId": MODEL_CONFIG_ID,
                    "value": OFFLINE_SPEC,
                }),
            );
            let refused = client.response(id);

            assert_eq!(
                refused["error"]["message"],
                format!("The agent \"{}\" blocks the model {OFFLINE_SPEC}", agent.id),
                "{refused}"
            );
            drop(client);
            host.shutdown();
        }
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
