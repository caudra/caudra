//! `/cd` from a structured client: moves an idle session to another directory in place, as
//! the TUI's `/cd` moves its tab, and answers the prompt once the session took the move. Only
//! a structured client loads the session again after the boundary a move draws, so any other
//! client's `/cd` goes to the model as text.

use std::path::Path;
use std::sync::Arc;

use agent_client_protocol_schema::v1::{
    AgentResponse, Error as AcpError, PromptResponse, StopReason,
};
use caudra_agent::session::cd::cd_target;
use caudra_agent::session::control::{SessionCommand, Transition, WorkspaceRebindTarget};
use caudra_agent::spaces::check_folder;
use caudra_config::spaces::SpaceContext;
use caudra_config::{fail_closed_permissions, try_load_permissions};

use crate::errors::{control_error, invalid_request, invalid_target, session_ended};
use crate::locked;
use crate::outbound::Caller;
use crate::owner::tell;
use crate::policy::ConnectionPolicy;
use crate::session::SessionState;

pub(crate) const CD_BUSY: &str = "cd: wait for the session to finish or stop it first";

impl SessionState {
    /// Moves the session to the directory `/cd args` names, refused while it works and where
    /// its space may not. A connection held to `policy` moves it only within the policy's
    /// roots.
    pub(crate) fn change_directory(
        &self,
        caller: Caller,
        args: &str,
        policy: Option<Arc<ConnectionPolicy>>,
    ) -> Result<(), AcpError> {
        {
            let pending = locked(&self.pending);
            if pending.agent_gone {
                return Err(session_ended());
            }
            let handle = self.owner.handle();
            if pending.turns.busy()
                || handle.cancels.current().is_some()
                || handle.queue.sender().is_processing()
            {
                return Err(invalid_request(CD_BUSY));
            }
        }
        let args = args.to_owned();
        let base = self.cwd.clone();
        let space = self.space.clone();
        let control = self.owner.detached_control();
        let outbound = self.outbound.clone();
        self.owner.dispatch(async move {
            let moved = async {
                let transition =
                    smol::unblock(move || rebind(&args, &base, policy.as_deref(), &space)).await?;
                tell(control.as_ref(), |reply| SessionCommand::Transition {
                    transition,
                    reply,
                })
                .await
                .map_err(control_error)?;
                Ok(AgentResponse::PromptResponse(PromptResponse::new(
                    StopReason::EndTurn,
                )))
            };
            outbound.reply(caller, moved.await);
        });
        Ok(())
    }
}

/// The move `/cd args` asks of a session working in `base`, under the permissions the
/// directory it names keeps. Blocks on the file system.
fn rebind(
    args: &str,
    base: &Path,
    policy: Option<&ConnectionPolicy>,
    space: &SpaceContext,
) -> Result<Transition, AcpError> {
    let cwd = cd_target(args, base).map_err(|error| invalid_target(&error))?;
    if let Some(policy) = policy {
        policy.admit_cwd(&cwd)?;
    }
    check_folder(space, &cwd).map_err(|error| invalid_target(&error.to_string()))?;
    let permissions = try_load_permissions(&cwd).unwrap_or_else(|_| fail_closed_permissions());
    Ok(Transition::Rebind(Box::new(WorkspaceRebindTarget::Local {
        cwd,
        permissions,
    })))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use caudra_agent::engine::run_in_process;
    use caudra_agent::headless::HeldRewinds;
    use caudra_agent::projects;
    use caudra_agent::session::cd::CD_NOT_A_DIRECTORY;
    use caudra_agent::session::control::{ControlError, TransitionReceipt};
    use caudra_storage::StateDir;
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::sessions::{PermissionMode, SessionDatabase};
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL, ItemKind, NewSpace};
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::asks::ClientProfile;
    use crate::commands::CD_COMMAND;
    use crate::outbound::ConnectionId;
    use crate::policy::OUTSIDE_ROOTS;
    use crate::test_support::{AgentQueue, PROMPT_ID, TestServer, settled};

    const SESSION_PROMPT: &str = "session/prompt";
    const NESTED: &str = "nested";
    const FILE: &str = "notes.txt";
    const MISSING: &str = "missing";
    const CD_PREFIX: &str = "cd: ";
    const ATTACHED: &str = "and this too";
    const REFUSED: &str = "cd: resolve the pending revert first";
    const END_TURN: &str = "end_turn";
    const RUN: u64 = 1;
    const ASKED: &str = "the move";
    const STATE: &str = "state";
    const CLIENT: &str = "Client";
    const ACTOR: &str = "test";

    /// A session working in a directory holding [`NESTED`] and [`FILE`], whose moves wait on
    /// the test's answer.
    struct Moving {
        test: TestServer,
        moves: HeldRewinds,
        dir: TempDir,
    }

    impl Moving {
        fn new() -> Self {
            let (mut test, moves) = TestServer::with_held_rewinds();
            let dir = TempDir::new().unwrap();
            fs::create_dir(dir.path().join(NESTED)).unwrap();
            fs::write(dir.path().join(FILE), "").unwrap();
            test.session_mut().cwd = dir.path().to_path_buf();
            let mut moving = Self { test, moves, dir };
            moving.structured(true);
            moving
        }

        fn structured(&mut self, structured: bool) {
            *self.test.server.client() = Some(ClientProfile {
                structured,
                ..ClientProfile::default()
            });
        }

        fn nested(&self) -> PathBuf {
            self.dir.path().join(NESTED).canonicalize().unwrap()
        }

        fn prompt(&mut self, prompt: Value) {
            let sid = self.test.sid.clone();
            self.test.server.handle_message(json!({
                "jsonrpc": "2.0",
                "id": PROMPT_ID,
                "method": SESSION_PROMPT,
                "params": {"sessionId": sid, "prompt": prompt},
            }));
        }

        fn cd(&mut self, args: &str) {
            self.prompt(json!([{"type": "text", "text": format!("/{CD_COMMAND} {args}")}]));
        }

        /// Why the session's client is refused what it sent, which the session never heard.
        fn refusal(&mut self) -> String {
            let answer = self.test.awaited_message();
            assert!(self.moves.is_empty(), "the session heard of a refused move");
            answer["error"]["message"].as_str().unwrap().to_owned()
        }
    }

    fn receipt() -> TransitionReceipt {
        TransitionReceipt {
            boundary_run_id: RUN,
            rewrite_generation: 0,
        }
    }

    #[test]
    fn cd_moves_the_session_and_answers_once_it_moved() {
        let mut moving = Moving::new();
        moving.cd(NESTED);

        let (transition, reply) = smol::block_on(settled(ASKED, moving.moves.next_applied()));
        let Transition::Rebind(target) = transition else {
            panic!("expected a move to another directory");
        };
        let WorkspaceRebindTarget::Local { cwd, .. } = *target;
        assert_eq!(cwd, moving.nested());
        reply.send(Ok(receipt()));

        let answer = moving.test.awaited_message();
        assert_eq!(answer["id"], PROMPT_ID);
        assert_eq!(answer["result"]["stopReason"], END_TURN);
        assert!(!moving.test.session().busy());
    }

    #[test]
    fn a_move_the_session_refuses_answers_its_reason() {
        let mut moving = Moving::new();
        moving.cd(NESTED);

        let (_, reply) = smol::block_on(settled(ASKED, moving.moves.next_applied()));
        reply.send(Err(ControlError::Failed(REFUSED.into())));

        assert_eq!(moving.test.awaited_message()["error"]["message"], REFUSED);
    }

    #[test_case(FILE, CD_NOT_A_DIRECTORY ; "a_file")]
    #[test_case(MISSING, CD_PREFIX ; "a_missing_path")]
    fn cd_to_no_directory_is_refused(args: &str, reason: &str) {
        let mut moving = Moving::new();
        moving.cd(args);
        let refused = moving.refusal();
        assert!(refused.starts_with(reason), "{refused}");
    }

    #[test]
    fn cd_is_refused_while_the_session_works() {
        let mut moving = Moving::new();
        let _armed = moving.test.session().headless().cancels.arm(RUN);
        moving.cd(NESTED);
        assert_eq!(moving.refusal(), CD_BUSY);
    }

    #[test]
    fn cd_outside_the_connections_roots_is_refused() {
        let mut moving = Moving::new();
        let root = moving.dir.path().join(NESTED).canonicalize().unwrap();
        moving
            .test
            .server
            .server
            .connections
            .get_mut(&ConnectionId::TEST)
            .unwrap()
            .policy = Some(Arc::new(ConnectionPolicy {
            allow_new_sessions: true,
            roots: vec![root],
            max_permission_mode: PermissionMode::Auto,
        }));
        moving.cd("..");
        let refused = moving.refusal();
        assert!(refused.ends_with(OUTSIDE_ROOTS), "{refused}");
    }

    #[test]
    fn cd_into_a_project_of_another_space_is_refused() {
        run_in_process();
        let mut moving = Moving::new();
        let state = StateDir::from_path(moving.dir.path().join(STATE));
        let database = SessionDatabase::open_state(&state).unwrap();
        let project = database
            .project_registry()
            .create(NESTED, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        projects::bind(&state, &moving.nested(), project, DecidedBy::Operator).unwrap();
        let client = NewSpace {
            name: CLIENT.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let client = database.spaces().create(client, ACTOR).unwrap().id;
        database
            .spaces()
            .set_home(ItemKind::Project, &project.to_string(), client, ACTOR)
            .unwrap();
        moving.test.session_mut().space = SpaceContext::enter(&state, None, GENERAL).unwrap();

        moving.cd(NESTED);

        let refused = moving.refusal();
        assert!(refused.contains(CLIENT), "{refused}");
    }

    #[test_case(false ; "from_a_plain_client")]
    #[test_case(true ; "with_more_than_its_text")]
    fn cd_the_session_cannot_take_reaches_the_model_as_typed(structured: bool) {
        let mut moving = Moving::new();
        moving.structured(structured);
        let inputs = AgentQueue::attach(moving.test.session_mut().headless_mut());
        let typed = format!("/{CD_COMMAND} {NESTED}");
        let mut prompt = vec![json!({"type": "text", "text": typed})];
        if structured {
            prompt.push(json!({"type": "text", "text": ATTACHED}));
        }
        moving.prompt(Value::Array(prompt));

        let input = inputs.next_prompt().expect("the prompt reaches the agent");
        assert!(input.message.starts_with(&typed), "{}", input.message);
        assert!(moving.moves.is_empty(), "the session was asked to move");
    }
}
