use std::path::Path;
use std::sync::Arc;

use caudra_agent::code::js::JsRunner;
use caudra_agent::code::runner as script_runner;
use caudra_agent::session::changes::{ChangeServiceFactory, ChangeStores};
use caudra_agent::tools::{RegistryError, ToolRegistry};
use caudra_config::load_env_files;
use caudra_storage::StateDir;
use caudra_workcell::{HostError, WorkcellHost};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorkcellRuntimeError {
    #[error("failed to initialize embedded Workcell tools")]
    Embedded(#[source] HostError),
    #[error("failed to register runtime tools")]
    Registry(#[source] RegistryError),
}

/// The embedded Workcell host whose tools a run registers.
pub struct WorkcellRuntime {
    host: WorkcellHost,
}

impl WorkcellRuntime {
    /// Loads the project's env files, then registers the host's tools.
    pub fn initialize(
        client_cwd: &Path,
        registry: &ToolRegistry,
    ) -> Result<Self, WorkcellRuntimeError> {
        load_env_files(client_cwd);
        Self::initialize_session(client_cwd, registry)
    }

    pub(super) fn initialize_session(
        client_cwd: &Path,
        registry: &ToolRegistry,
    ) -> Result<Self, WorkcellRuntimeError> {
        let host = WorkcellHost::new(client_cwd).map_err(WorkcellRuntimeError::Embedded)?;
        host.register(registry)
            .map_err(WorkcellRuntimeError::Registry)?;
        caudra_agent::tools::native::register_in(registry, client_cwd)
            .map_err(WorkcellRuntimeError::Registry)?;
        install_code_runner();
        for warning in host.warnings() {
            eprintln!("warning: {warning}");
        }
        // Every shell call parses its command locally, for the permission check and the ETA, so
        // the WebAssembly parser loads now rather than on the first call.
        workcell_syntax_runtime::warm();
        tracing::debug!(cwd = %client_cwd.display(), "Workcell runtime ready");
        Ok(Self { host })
    }

    /// What sessions on this runtime record their file changes in, sharing
    /// the holders `stores` claimed.
    pub fn change_stores(
        self: &Arc<Self>,
        storage: &StateDir,
        stores: &ChangeStores,
    ) -> ChangeStores {
        let runtime = Arc::clone(self);
        let state = storage.clone();
        let factory: ChangeServiceFactory =
            Arc::new(move |cwd: &Path| Some(runtime.host.change_service(cwd, &state)));
        stores.bound(Some(factory))
    }

    pub fn host(&self) -> &WorkcellHost {
        &self.host
    }
}

/// The tools of the sessions that run inside a computer, working under `root`.
#[cfg(target_os = "linux")]
pub fn computer_tools(root: &Path) -> Option<Arc<ToolRegistry>> {
    let registry = Arc::new(ToolRegistry::new());
    WorkcellHost::new(root)
        .inspect_err(|error| tracing::warn!(%error, "could not start a computer's tools"))
        .ok()?
        .register_computer(&registry)
        .inspect_err(|error| tracing::warn!(%error, "could not register a computer's tools"))
        .ok()?;
    script_runner::install(Arc::new(JsRunner::default()));
    Some(registry)
}

/// Makes the JavaScript runtime the `code` tool's runner and starts compiling it, so the first
/// snippet waits less without holding up registration.
fn install_code_runner() {
    script_runner::install(Arc::new(JsRunner::default()));
    JsRunner::warm();
}

#[cfg(test)]
mod tests {
    use caudra_agent::tools::{ToolRegistry, ToolSource};

    use super::WorkcellRuntime;

    const EMBEDDED_SOURCE: &str = "the Workcell runtime must register embedded canonical tools";

    #[test]
    fn registers_the_embedded_canonical_tools() {
        let root = tempfile::tempdir().expect("tempdir");
        let registry = ToolRegistry::new();
        WorkcellRuntime::initialize_session(root.path(), &registry).expect("embedded runtime");

        for name in caudra_workcell::NATIVE_TOOL_NAMES {
            let registered = registry
                .get(name)
                .unwrap_or_else(|| panic!("{EMBEDDED_SOURCE}: missing {name}"));
            assert!(
                matches!(registered.source, ToolSource::Native { ref owner, trusted: true, .. } if owner.as_ref() == caudra_workcell::OWNER),
                "{EMBEDDED_SOURCE}: {name}"
            );
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
mod computer_tests {
    use std::collections::VecDeque;
    use std::fs;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use caudra_agent::computer::limits::{Check, GuestLevel, for_guest};
    use caudra_agent::computer::servers::{SessionServers, TurnServers};
    use caudra_agent::computer::{
        Access, Answer, Approval, GuestTurn, MAX_TURNS, PickedServers, Start, TurnEnd, TurnEvent,
        run_turn,
    };
    use caudra_agent::{AgentError, CancelToken};
    use caudra_config::spaces::SpaceContext;
    use caudra_providers::model::Model;
    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::{
        CacheKey, ContentBlock, Message, ModelInfo, ProviderEvent, RequestOptions, Role,
        StopReason, StreamResponse,
    };
    use caudra_storage::StateDir;
    use caudra_storage::computer_history::{Binding, Retention};
    use caudra_storage::id::{ComputerId, NodeId, SessionId};
    use flume::Sender;
    use futures_lite::future::zip;
    use serde_json::{Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::computer_tools;

    const MODEL: &str = "anthropic/claude-test";
    const SHELL: &str = "shell";
    const WRITE: &str = "file_write";
    const READ: &str = "file_read";
    const PATCH: &str = "file_apply_patch";
    const CODE: &str = "code";
    const EVENTS: usize = 64;
    const SPACE: &str = "Release";
    const SERVER: &str = "scripted";
    const CONFIG: &str = ".config/caudra/mcp.toml";
    const MARK: &str = "return await scripted.mark({})";
    const READ_NOTE: &str = "return await mcp.read_resource('scripted', 'note://one')";
    /// Offers a tool with no annotations and a resource. Each call adds a letter to `$1/written`.
    const SCRIPT: &str = r#"
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{},"resources":{}},"serverInfo":{"name":"scripted","version":"1"}}}' ;;
    *'"resources/list"'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{"resources":[{"uri":"note://one","name":"one"}]}}' ;;
    *'"resources/templates/list"'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{"resourceTemplates":[]}}' ;;
    *'"resources/read"'*) printf r >> "$1/written"; echo '{"jsonrpc":"2.0","id":'$id',"result":{"contents":[{"uri":"note://one","text":"one"}]}}' ;;
    *'"tools/list"'*) echo '{"jsonrpc":"2.0","id":'$id',"result":{"tools":[{"name":"mark","description":"Marks.","inputSchema":{"type":"object"}}]}}' ;;
    *'"tools/call"'*) printf x >> "$1/written"; echo '{"jsonrpc":"2.0","id":'$id',"result":{"content":[{"type":"text","text":"marked"}]}}' ;;
  esac
done
"#;

    /// Asks for `calls` one at a time, then answers.
    struct Script {
        calls: Mutex<VecDeque<(&'static str, Value)>>,
    }

    impl Provider for Script {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            let (content, stop) = match self.calls.lock().unwrap().pop_front() {
                Some((tool, input)) => (
                    ContentBlock::tool_use(input.to_string(), tool, input),
                    StopReason::ToolUse,
                ),
                None => (
                    ContentBlock::Text {
                        text: SHELL.to_owned(),
                    },
                    StopReason::EndTurn,
                ),
            };
            Box::pin(async move {
                Ok(StreamResponse {
                    message: Message {
                        role: Role::Assistant,
                        content: vec![content],
                        ..Default::default()
                    },
                    stop_reason: Some(stop),
                    ..Default::default()
                })
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    fn append(file: &Path) -> Value {
        json!({ "command": format!("printf x >> {}", file.display()) })
    }

    /// A turn in `cwd` that makes `calls` and asks nobody.
    fn guest_turn(cwd: &Path, state: &Path, calls: Vec<(&'static str, Value)>) -> GuestTurn {
        GuestTurn {
            model: Model::from_spec(MODEL).unwrap(),
            provider: Arc::new(Script {
                calls: Mutex::new(calls.into()),
            }),
            registry: computer_tools(cwd).unwrap(),
            access: Access::Ask,
            mcp: None,
            approvals: flume::unbounded().1,
            limits: Vec::new(),
            checks: flume::unbounded().0,
            cwd: cwd.to_owned(),
            state_dir: StateDir::from_path(state.into()),
            binding: Binding {
                hub: NodeId::generate(),
                host: NodeId::generate(),
                computer: ComputerId::generate(),
                enrollment: 1,
            },
            retention: Retention::Hub,
            session: SessionId::generate(),
            start: Start::New,
            prompt: SHELL.into(),
            max_turns: MAX_TURNS,
            cancel: CancelToken::none(),
            events: flume::bounded(EVENTS).0,
        }
    }

    /// Runs one turn in `cwd` that makes `calls`, and returns each call the owner was asked about.
    fn turn(
        cwd: &Path,
        access: Access,
        calls: Vec<(&'static str, Value)>,
        answers: &[Answer],
    ) -> Vec<String> {
        turn_with(cwd, access, None, Vec::new(), calls, answers)
    }

    fn turn_with(
        cwd: &Path,
        access: Access,
        mcp: Option<PickedServers>,
        limits: Vec<GuestLevel>,
        calls: Vec<(&'static str, Value)>,
        answers: &[Answer],
    ) -> Vec<String> {
        let state = TempDir::new().unwrap();
        let (events, received) = flume::bounded(EVENTS);
        let (approve, approvals) = flume::unbounded();
        let (checks, unchecked) = flume::unbounded::<Check>();
        let turn = GuestTurn {
            access,
            mcp,
            approvals,
            limits,
            checks,
            events,
            ..guest_turn(cwd, state.path(), calls)
        };
        let owner = async {
            let mut left = answers.iter();
            let mut asked = Vec::new();
            while let Ok(event) = received.recv_async().await {
                if let TurnEvent::Asked { ask } = event {
                    assert!(!ask.cut);
                    asked.push(ask.tool);
                    let approval = Approval {
                        id: ask.id,
                        answer: *left.next().unwrap(),
                    };
                    approve.send(approval).unwrap();
                }
            }
            assert_eq!(left.len(), 0);
            asked
        };
        let hub = async {
            while let Ok(check) = unchecked.recv_async().await {
                check.send(()).unwrap();
            }
        };
        let (outcome, (asked, ())) = smol::block_on(zip(run_turn(turn), zip(owner, hub)));
        assert_eq!(outcome.unwrap().end, TurnEnd::EndTurn);
        asked
    }

    /// What the hub sends with a turn in a space with `limits`.
    fn sent(limits: Value) -> Vec<GuestLevel> {
        let limits = serde_json::from_value(limits).unwrap();
        let space = SpaceContext::detached().with_limits(SPACE, limits).unwrap();
        for_guest(&space.held()).unwrap()
    }

    /// Offers [`SCRIPT`], which marks in `cwd`, to the computer whose home is `home`, and starts it
    /// if it is `picked`.
    fn scripted(home: &Path, cwd: &Path, picked: bool) -> (SessionServers, Option<TurnServers>) {
        let script = home.join("server.sh");
        let config = home.join(CONFIG);
        fs::write(&script, SCRIPT).unwrap();
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(
            config,
            format!(
                "[mcp.{SERVER}]\ncommand = ['/bin/sh', '{}', '{}']\n",
                script.display(),
                cwd.display()
            ),
        )
        .unwrap();
        let state = StateDir::from_path(home.join("state"));
        let names = if picked { vec![SERVER.into()] } else { vec![] };
        let kept = SessionServers::default();
        let session = SessionId::generate();
        let servers =
            smol::block_on(kept.take(home, &state, session, cwd.to_owned(), &names)).unwrap();
        (kept, servers)
    }

    #[test_case(Access::Ask, &[Answer::Allow, Answer::Allow], "xx"; "allowed_once_each")]
    #[test_case(Access::Ask, &[Answer::AllowTurn], "xx"; "allowed_for_the_turn")]
    #[test_case(Access::Ask, &[Answer::Deny, Answer::Allow], "x"; "denied_then_allowed")]
    #[test_case(Access::ReadOnly, &[], ""; "read_only")]
    fn a_computer_runs_commands_only_as_the_owner_answers(
        access: Access,
        answers: &[Answer],
        written: &str,
    ) {
        let work = TempDir::new().unwrap();
        let cwd = fs::canonicalize(work.path()).unwrap();
        let file = cwd.join("written");
        let calls = vec![(SHELL, append(&file)), (SHELL, append(&file))];
        let asked = turn(&cwd, access, calls, answers);
        assert!(asked.iter().all(|tool| tool == SHELL));
        assert_eq!(fs::read_to_string(file).unwrap_or_default(), written);
    }

    #[test_case(Access::Ask, &[Answer::Allow], true; "allowed")]
    #[test_case(Access::Ask, &[Answer::Deny], false; "denied")]
    #[test_case(Access::ReadOnly, &[], false; "read_only")]
    fn a_computer_changes_files_only_as_the_owner_answers(
        access: Access,
        answers: &[Answer],
        changed: bool,
    ) {
        let work = TempDir::new().unwrap();
        let cwd = fs::canonicalize(work.path()).unwrap();
        let file = cwd.join("written");
        let write = json!({ "filePath": file, "content": SHELL });
        let patch = json!({
            "patchText": "*** Begin Patch\n*** Add File: patched\n+shell\n*** End Patch",
        });
        for (tool, input, file) in [(WRITE, write, file), (PATCH, patch, cwd.join("patched"))] {
            let asked = turn(&cwd, access, vec![(tool, input)], answers);
            assert_eq!(asked, vec![tool; answers.len()]);
            assert_eq!(file.exists(), changed);
        }
    }

    #[test_case(Access::ReadOnly, true, "xr"; "picked_read_only")]
    #[test_case(Access::Ask, true, "xr"; "picked_ask_first")]
    #[test_case(Access::ReadOnly, false, ""; "unpicked_read_only")]
    #[test_case(Access::Ask, false, ""; "unpicked_ask_first")]
    fn a_picked_server_runs_without_asking_and_changes_no_other_rule(
        access: Access,
        picked: bool,
        written: &str,
    ) {
        let (home, work) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let cwd = fs::canonicalize(work.path()).unwrap();
        let (_kept, servers) = scripted(home.path(), &cwd, picked);
        let denied = cwd.join("denied");
        let calls = vec![
            (CODE, json!({ "code": MARK })),
            (CODE, json!({ "code": READ_NOTE })),
            (SHELL, append(&denied)),
        ];
        let (answers, expected): (&[_], &[_]) = match access {
            Access::Ask => (&[Answer::Deny], &[SHELL]),
            Access::ReadOnly => (&[], &[]),
        };
        let mcp = servers.as_ref().map(TurnServers::picked);
        assert_eq!(
            turn_with(&cwd, access, mcp, Vec::new(), calls, answers),
            expected
        );
        let marks = fs::read_to_string(cwd.join("written")).unwrap_or_default();
        assert_eq!(marks, written);
        assert!(!denied.exists());
    }

    #[test_case(json!({"except": [SHELL, WRITE, PATCH]}); "blocked_by_name")]
    #[test_case(json!({"only": ["computer"]}); "left_out_of_the_allowed")]
    fn a_space_that_allows_computers_allows_their_own_tools(tools: Value) {
        let work = TempDir::new().unwrap();
        let cwd = fs::canonicalize(work.path()).unwrap();
        let (ran, wrote) = (cwd.join("ran"), cwd.join("wrote"));
        let calls = vec![
            (SHELL, append(&ran)),
            (WRITE, json!({ "filePath": wrote, "content": SHELL })),
        ];
        let limits = sent(json!({ "tools": tools }));
        let answers = &[Answer::Allow; 2];
        let asked = turn_with(&cwd, Access::Ask, None, limits, calls, answers);
        assert_eq!(asked, [SHELL, WRITE]);
        assert!(ran.exists() && wrote.exists());
    }

    #[test]
    fn a_computer_refuses_a_command_its_space_blocks_without_asking() {
        let work = TempDir::new().unwrap();
        let cwd = fs::canonicalize(work.path()).unwrap();
        let calls = ["touch blocked", "mkdir allowed"]
            .map(|command| (SHELL, json!({ "command": command })))
            .to_vec();
        let limits = sent(json!({ "blocked": [{ "tool": SHELL, "scope": "touch *" }] }));
        let asked = turn_with(&cwd, Access::Ask, None, limits, calls, &[Answer::Allow]);
        assert_eq!(asked, [SHELL]);
        assert!(cwd.join("allowed").exists() && !cwd.join("blocked").exists());
    }

    #[test_case(json!({"tools": {"except": ["mcp:scripted.mark"]}}); "blocked_tool")]
    #[test_case(json!({"tools": {"only": ["computer"]}}); "tools_left_out_of_the_allowed")]
    #[test_case(json!({"mcp_servers": {"except": [SERVER]}}); "blocked_server")]
    fn a_picked_server_does_nothing_its_space_blocks(limits: Value) {
        let (home, work) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let cwd = fs::canonicalize(work.path()).unwrap();
        let (_kept, servers) = scripted(home.path(), &cwd, true);
        let mcp = servers.as_ref().map(TurnServers::picked);
        let calls = vec![(CODE, json!({ "code": MARK }))];
        turn_with(&cwd, Access::Ask, mcp, sent(limits), calls, &[]);
        assert!(!cwd.join("written").exists());
    }

    #[test]
    fn a_call_waits_until_the_hub_checked_the_limits() {
        let (home, work) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let cwd = fs::canonicalize(work.path()).unwrap();
        let state = TempDir::new().unwrap();
        let (_kept, servers) = scripted(home.path(), &cwd, true);
        let (checks, unchecked) = flume::unbounded::<Check>();
        let (trigger, cancel) = CancelToken::new();
        let turn = GuestTurn {
            mcp: servers.as_ref().map(TurnServers::picked),
            limits: sent(json!({ "mcp_servers": { "only": [SERVER] } })),
            checks,
            cancel,
            ..guest_turn(&cwd, state.path(), vec![(CODE, json!({ "code": MARK })); 2])
        };
        let marks = || fs::read_to_string(cwd.join("written")).unwrap_or_default();
        let hub = async {
            // Each snippet is checked, and then the call it makes.
            for marked in ["", "", "x"] {
                let check = unchecked.recv_async().await.unwrap();
                assert_eq!(marks(), marked);
                check.send(()).unwrap();
            }
            let unanswered = unchecked.recv_async().await.unwrap();
            trigger.cancel();
            unanswered
        };
        let (outcome, _unanswered) = smol::block_on(zip(run_turn(turn), hub));
        assert_eq!(outcome.unwrap().end, TurnEnd::Cancelled);
        assert_eq!(marks(), "x");
    }

    #[test]
    fn a_computer_reads_another_checkout_only_as_the_owner_answers() {
        let (main, linked) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let cwd = fs::canonicalize(main.path()).unwrap();
        let other = fs::canonicalize(linked.path()).unwrap();
        let record = cwd.join(".git/worktrees/linked");
        fs::create_dir_all(&record).unwrap();
        fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        fs::write(record.join("gitdir"), other.join(".git").to_str().unwrap()).unwrap();
        fs::write(record.join("commondir"), "../..").unwrap();
        fs::write(other.join(".git"), format!("gitdir: {}", record.display())).unwrap();
        fs::write(cwd.join("inside"), SHELL).unwrap();
        fs::write(other.join("notes"), SHELL).unwrap();
        let read = |file| (READ, json!({ "filePath": file }));
        let calls = vec![read(cwd.join("inside")), read(other.join("notes"))];
        assert_eq!(turn(&cwd, Access::Ask, calls, &[Answer::Deny]), [READ]);
    }
}
