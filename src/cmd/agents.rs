//! `caudra agents`: the persistent agents of the hub this machine's server
//! runs, reached as `caudra message tokens` reaches its ingress tokens.

use std::env;
use std::io::{self, Write};
use std::num::NonZeroU32;

use caudra_agent::origin_capture::SESSION_VARIABLE;
use caudra_agent::peers::handle_address;
use caudra_agent::peers::hub::OWNER_ONLY;
use caudra_serve::agents::{
    AgentView, CreateAgent, EditAgent, LifecycleChange, ReclaimAlias, change_agent, create_agent,
    edit_agent, list_agents, reclaim_alias, show_agent,
};
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentDefinition, WakeLimits};
use caudra_storage::spaces::limits::Limits;
use caudra_storage::spaces::{SpaceTree, scoped};
use clap::ValueEnum;
use color_eyre::Result;
use color_eyre::eyre::{Context, bail, ensure, eyre};

use super::limits;
use super::message::{SEPARATOR, local_time, naming_spaces, require_owner};
use crate::cli::{AgentAction, AgentDefinitionArgs, AgentTarget, CeilingArg, Cli, InboundArg};

const LOCAL_ONLY: &str = "persistent agents live on this machine's hub; drop --ephemeral";
const NO_AGENTS: &str = "No persistent agents";
const NO_DEFINITION: &str = "the hub holds no definition for this agent";
const BUILD_MODE: &str = "build";
const DEFAULT_INBOUND: InboundArg = InboundArg::Auto;
const DEFAULT_CEILING: CeilingArg = CeilingArg::Ask;
const DEFAULT_MAX_CONCURRENT: NonZeroU32 = NonZeroU32::MIN;
const DEFAULT_PER_HOUR: NonZeroU32 = NonZeroU32::new(60).unwrap();
const NODE_LABEL: &str = "node";
const REVISION_LABEL: &str = "revision";
const MODEL_LABEL: &str = "model";
const PROFILE_LABEL: &str = "profile";
const INBOUND_LABEL: &str = "inbound";
const CEILING_LABEL: &str = "ceiling";
const DISABLED: &str = "disabled";
const CONVERSATION_LABEL: &str = "conversation";
const GENERATION_LABEL: &str = "generation";
const NAMED_BY_ID: &str = "senders name its id";
const CREATED_LABEL: &str = "created";
const LIMITS_IGNORED: &str =
    "was saved without its limits, because the running Caudra server is older than this command";

pub fn run(action: AgentAction, cli: &Cli) -> Result<()> {
    if cli.ephemeral {
        bail!(LOCAL_ONLY);
    }
    ensure!(
        !sets_limits(&action) || env::var_os(SESSION_VARIABLE).is_none(),
        OWNER_ONLY
    );
    let state = StateDir::resolve().context("resolve data directory")?;
    require_owner(&state)?;
    on_hub(&state, action, &mut io::stdout().lock())
}

/// Whether `action` could lift the limits of the agent whose shell runs it.
fn sets_limits(action: &AgentAction) -> bool {
    match action {
        AgentAction::Create { definition, .. } => definition.limits.is_some(),
        AgentAction::Edit {
            definition,
            no_limits,
            ..
        } => *no_limits || definition.limits.is_some(),
        _ => false,
    }
}

fn on_hub(state: &StateDir, action: AgentAction, out: &mut impl Write) -> Result<()> {
    let (view, json) = match action {
        AgentAction::List { json } => {
            let agents = list_agents(state)?;
            if agents.is_empty() && !json {
                writeln!(out, "{NO_AGENTS}")?;
            }
            return write_agents(state, &agents, json, out);
        }
        AgentAction::Show(AgentTarget { agent, json }) => (show_agent(state, &agent)?, json),
        AgentAction::Create {
            alias,
            node,
            cwd,
            definition,
            disabled,
            json,
        } => {
            let request = CreateAgent {
                space: None,
                alias,
                node,
                definition: new_definition(cwd, definition, !disabled)?,
            };
            let saved = create_agent(state, &request)?;
            check_saved(&saved, &request.definition.limits)?;
            (saved, json)
        }
        AgentAction::Edit {
            target,
            revision,
            cwd,
            definition,
            default_model,
            default_profile,
            no_limits,
            enable,
            disable,
        } => {
            let current = show_agent(state, &target.agent)?
                .revision
                .ok_or_else(|| eyre!(NO_DEFINITION))?;
            let mut changed = edited(current.definition, definition)?;
            if let Some(cwd) = cwd {
                changed.cwd = cwd;
            }
            if default_model {
                changed.model = None;
            }
            if default_profile {
                changed.profile = None;
            }
            if no_limits {
                changed.limits = Limits::default();
            }
            if enable || disable {
                changed.enabled = enable;
            }
            let request = EditAgent {
                revision: revision.unwrap_or(current.revision),
                definition: changed,
            };
            let saved = edit_agent(state, &target.agent, &request)?;
            check_saved(&saved, &request.definition.limits)?;
            (saved, target.json)
        }
        AgentAction::Pause(target) => lifecycle(state, target, LifecycleChange::Pause)?,
        AgentAction::Resume(target) => lifecycle(state, target, LifecycleChange::Resume)?,
        AgentAction::Retire(target) => lifecycle(state, target, LifecycleChange::Retire)?,
        AgentAction::Reclaim {
            alias,
            old,
            new,
            json,
        } => {
            let request = ReclaimAlias { alias, old };
            (reclaim_alias(state, &new.to_string(), &request)?, json)
        }
    };
    write_agents(state, &[view], json, out)
}

/// Fails when the answer `view` lacks the limits that were `sent`, because a
/// server older than limits saves an agent without them.
fn check_saved(view: &AgentView, sent: &Limits) -> Result<()> {
    let id = view.agent.id;
    ensure!(
        view.revision
            .as_ref()
            .is_some_and(|revision| revision.definition.limits == *sent),
        "Agent {id} {LIMITS_IGNORED}. Restart the server with `caudra serve restart`, then set the limits with `caudra agents edit {id} --limits FILE`."
    );
    Ok(())
}

fn lifecycle(
    state: &StateDir,
    target: AgentTarget,
    change: LifecycleChange,
) -> Result<(AgentView, bool)> {
    Ok((change_agent(state, &target.agent, change)?, target.json))
}

/// A build-mode definition working in `cwd`, with what `args` sets and the
/// defaults for the rest.
fn new_definition(
    cwd: String,
    args: AgentDefinitionArgs,
    enabled: bool,
) -> Result<AgentDefinition> {
    let defaults = AgentDefinition {
        cwd,
        model: None,
        profile: None,
        mode: BUILD_MODE.to_owned(),
        inbound_policy: name(DEFAULT_INBOUND),
        permission_ceiling: name(DEFAULT_CEILING),
        enabled,
        wake: WakeLimits {
            max_concurrent: DEFAULT_MAX_CONCURRENT,
            per_hour: DEFAULT_PER_HOUR,
        },
        budget: None,
        limits: Limits::default(),
        subscriptions: Default::default(),
    };
    edited(defaults, args)
}

fn edited(definition: AgentDefinition, args: AgentDefinitionArgs) -> Result<AgentDefinition> {
    let limits = args.limits.as_deref().map(limits::read).transpose()?;
    Ok(AgentDefinition {
        model: args.model.or(definition.model),
        profile: args.profile.or(definition.profile),
        inbound_policy: args.inbound.map_or(definition.inbound_policy, name),
        permission_ceiling: args.ceiling.map_or(definition.permission_ceiling, name),
        wake: WakeLimits {
            max_concurrent: args
                .max_concurrent
                .unwrap_or(definition.wake.max_concurrent),
            per_hour: args.per_hour.unwrap_or(definition.wake.per_hour),
        },
        limits: limits.unwrap_or(definition.limits),
        ..definition
    })
}

/// The name the hub stores for `value`, as clap spells it.
fn name(value: impl ValueEnum) -> String {
    value
        .to_possible_value()
        .map(|possible| possible.get_name().to_owned())
        .unwrap_or_default()
}

fn write_agents(
    state: &StateDir,
    agents: &[AgentView],
    json: bool,
    out: &mut impl Write,
) -> Result<()> {
    if json {
        for agent in agents {
            writeln!(out, "{}", serde_json::to_string(agent)?)?;
        }
        return Ok(());
    }
    let spaces = naming_spaces(state, agents.iter().map(|agent| agent.space))?;
    for agent in agents {
        writeln!(out, "{}", render(agent, &spaces))?;
    }
    Ok(())
}

fn render(view: &AgentView, spaces: &SpaceTree) -> String {
    let agent = &view.agent;
    let mut parts = vec![agent.id.to_string()];
    if let Some(alias) = &view.alias {
        parts.push(handle_address(
            &spaces.name(&scoped(view.space, &alias.alias)),
        ));
        if alias.requires_agent_id {
            parts.push(NAMED_BY_ID.to_owned());
        }
    }
    parts.push(agent.lifecycle.to_string());
    parts.push(format!("{NODE_LABEL} {}", agent.node));
    if let Some(revision) = &view.revision {
        let definition = &revision.definition;
        parts.push(format!("{REVISION_LABEL} {}", revision.revision));
        parts.push(definition.cwd.clone());
        if let Some(model) = &definition.model {
            parts.push(format!("{MODEL_LABEL} {model}"));
        }
        if let Some(profile) = &definition.profile {
            parts.push(format!("{PROFILE_LABEL} {profile}"));
        }
        parts.push(format!("{INBOUND_LABEL} {}", definition.inbound_policy));
        parts.push(format!("{CEILING_LABEL} {}", definition.permission_ceiling));
        parts.extend(
            definition
                .limits
                .parts()
                .into_iter()
                .map(|(part, value)| format!("{part} {value}")),
        );
        if !definition.enabled {
            parts.push(DISABLED.to_owned());
        }
    }
    if let Some(conversation) = &view.conversation {
        parts.push(format!(
            "{CONVERSATION_LABEL} {} ({GENERATION_LABEL} {})",
            conversation.session, conversation.generation
        ));
    }
    parts.push(format!("{CREATED_LABEL} {}", local_time(agent.created_ms)));
    parts.join(SEPARATOR)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use caudra_serve::agents::AgentView;
    use caudra_storage::StateDir;
    use caudra_storage::agents::{Agent, AliasBinding, Lifecycle};
    use caudra_storage::id::{AgentId, SpaceId};
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::spaces::limits::Limits;
    use caudra_storage::spaces::{ALL_SPACES, GENERAL, NewSpace};
    use clap::Parser;
    use tempfile::tempdir;
    use test_case::test_case;

    use super::{BUILD_MODE, DEFAULT_PER_HOUR, edited, name, new_definition, write_agents};
    use crate::cli::{AgentAction, AgentDefinitionArgs, CeilingArg, Cli, Command, InboundArg};

    const NODE: &str = "hub";
    const ALIAS: &str = "peer_deployer";
    const SPACE: &str = "Release";
    const CWD: &str = "/work/agent";
    const MODEL: &str = "anthropic/claude-test";
    const LIMITS: &str = "effort = \"high\"\n";
    const EFFORT: &str = "high";

    fn parsed(args: &[&str]) -> Option<AgentAction> {
        match Cli::try_parse_from(args).ok()?.command? {
            Command::Agents { action } => Some(action),
            _ => None,
        }
    }

    #[test_case(&["caudra", "agents", "edit", "deployer", "--model", MODEL], true; "model")]
    #[test_case(&["caudra", "agents", "edit", "@deployer", "--disable"], true; "disable")]
    #[test_case(&["caudra", "agents", "edit", "deployer", "--default-model"], true; "default_model")]
    #[test_case(&["caudra", "agents", "edit", "deployer", "--no-limits"], true; "no_limits")]
    #[test_case(&["caudra", "agents", "edit", "deployer"], false; "no_change")]
    #[test_case(&["caudra", "agents", "edit", "deployer", "--enable", "--disable"], false; "enable_and_disable")]
    #[test_case(&["caudra", "agents", "edit", "not a name", "--disable"], false; "invalid_agent")]
    #[test_case(&["caudra", "agents", "show", "@Release/deployer"], true; "agent_of_a_space")]
    #[test_case(&["caudra", "agents", "create", "--cwd", CWD, "--alias", "Release/deployer"], false; "create_with_a_space")]
    #[test_case(&["caudra", "agents", "reclaim", "deployer", "--old", "deployer", "--new", "x"], false; "reclaim_needs_ids")]
    fn agent_commands_parse_only_when_complete(args: &[&str], accepted: bool) {
        assert_eq!(parsed(args).is_some(), accepted);
    }

    #[test]
    fn an_edit_keeps_what_its_flags_leave_unset() {
        let Some(AgentAction::Create { definition, .. }) = parsed(&[
            "caudra",
            "agents",
            "create",
            "--cwd",
            CWD,
            "--inbound",
            "hold",
        ]) else {
            panic!("create did not parse");
        };
        let created = new_definition(CWD.to_owned(), definition, true).unwrap();
        let Some(AgentAction::Edit { definition, .. }) = parsed(&[
            "caudra",
            "agents",
            "edit",
            "deployer",
            "--model",
            MODEL,
            "--ceiling",
            "yolo",
        ]) else {
            panic!("edit did not parse");
        };

        let changed = edited(created, definition).unwrap();

        assert_eq!(
            (
                changed.cwd.as_str(),
                changed.mode.as_str(),
                changed.model.as_deref(),
                changed.inbound_policy,
                changed.permission_ceiling,
                changed.wake.per_hour,
            ),
            (
                CWD,
                BUILD_MODE,
                Some(MODEL),
                name(InboundArg::Hold),
                name(CeilingArg::Yolo),
                DEFAULT_PER_HOUR,
            )
        );
    }

    fn edit(flags: &[&str]) -> AgentDefinitionArgs {
        let command = ["caudra", "agents", "edit", "deployer"];
        match parsed(&[&command, flags].concat()) {
            Some(AgentAction::Edit { definition, .. }) => definition,
            _ => panic!("edit did not parse"),
        }
    }

    #[test]
    fn an_edit_takes_its_limits_from_a_file_and_keeps_them_without_one() {
        let directory = tempdir().unwrap();
        let file = directory.path().join("limits.toml");
        fs::write(&file, LIMITS).unwrap();
        let limited = new_definition(
            CWD.to_owned(),
            edit(&["--limits", file.to_str().unwrap()]),
            true,
        )
        .unwrap();

        let kept = edited(limited, edit(&["--model", MODEL])).unwrap();

        assert_eq!(kept.limits.effort.as_deref(), Some(EFFORT));
    }

    fn agent_in(space: SpaceId) -> AgentView {
        let id = AgentId::generate();
        AgentView {
            agent: Agent {
                id,
                node: NODE.to_owned(),
                origin_hub: NODE.to_owned(),
                persistent: true,
                generated: false,
                lifecycle: Lifecycle::Active,
                created_ms: 0,
                seen_ms: 0,
            },
            space,
            alias: Some(AliasBinding {
                alias: ALIAS.to_owned(),
                generation: 1,
                agent: id,
                requires_agent_id: false,
                bound_ms: 0,
                retired_ms: None,
            }),
            revision: None,
            conversation: None,
        }
    }

    #[cfg(unix)]
    mod with_an_older_server {
        use std::fs;
        use std::io::{self, BufRead, BufReader, Read, Write};
        use std::os::unix::net::{UnixListener, UnixStream};
        use std::process;
        use std::thread;

        use caudra_serve::agents::AgentView;
        use caudra_storage::agents::Revision;
        use caudra_storage::serve_record::serve_record_path;
        use caudra_storage::spaces::GENERAL;
        use caudra_storage::{ServeLock, StateDir, atomic_write_permissions, try_serve_lock};
        use serde_json::json;
        use tempfile::tempdir;
        use test_case::test_case;

        use super::super::{LIMITS_IGNORED, new_definition, on_hub};
        use super::{CWD, LIMITS, MODEL, agent_in, edit, parsed};

        const LIMITS_FILE: &str = "limits.toml";
        const SOCKET: &str = "older.sock";
        const VERSION: &str = "0.0.0";
        const URL: &str = "http://127.0.0.1:1";
        /// The encoding of 32 bytes, as every server's secret is.
        const SECRET: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
        const RECORD_MODE: u32 = 0o600;
        const CONTENT_LENGTH: &str = "content-length: ";

        /// Runs a stand-in for the server of `state` that answers every request with `view`.
        fn serve(state: &StateDir, view: &AgentView) -> ServeLock {
            let lock = try_serve_lock(state).unwrap().unwrap();
            let socket = state.persistent_path().join(SOCKET);
            let listener = UnixListener::bind(&socket).unwrap();
            let record = json!({
                "pid": process::id(),
                "version": VERSION,
                "url": URL,
                "socket": socket,
                "secret": SECRET,
            });
            atomic_write_permissions(
                &serve_record_path(state),
                record.to_string().as_bytes(),
                RECORD_MODE,
            )
            .unwrap();
            let view = serde_json::to_string(view).unwrap();
            thread::spawn(move || {
                for stream in listener.incoming() {
                    answer(stream.unwrap(), &view);
                }
            });
            lock
        }

        fn answer(stream: UnixStream, view: &str) {
            let mut request = BufReader::new(stream);
            let head: Vec<String> = (request.by_ref().lines())
                .map(Result::unwrap)
                .take_while(|line| !line.is_empty())
                .collect();
            let body = (head.iter())
                .find_map(|line| line.strip_prefix(CONTENT_LENGTH))
                .map_or(0, |length| length.parse().unwrap());
            io::copy(&mut request.by_ref().take(body), &mut io::sink()).unwrap();
            write!(
                request.get_mut(),
                "HTTP/1.1 200 OK\r\n{CONTENT_LENGTH}{}\r\nconnection: close\r\n\r\n{view}",
                view.len()
            )
            .unwrap();
        }

        #[test_case(&["create", "--cwd", CWD], LIMITS, true; "create_kept")]
        #[test_case(&["create", "--cwd", CWD], "", false; "create_ignored")]
        #[test_case(&["edit", "deployer"], LIMITS, true; "edit_kept")]
        #[test_case(&["edit", "deployer"], "", false; "edit_ignored")]
        fn limits_an_older_server_ignored_fail_the_command(
            command: &[&str],
            saved: &str,
            accepted: bool,
        ) {
            let directory = tempdir().unwrap();
            let state = StateDir::from_path(directory.path().to_path_buf());
            let file = directory.path().join(LIMITS_FILE);
            fs::write(&file, LIMITS).unwrap();
            let limits = ["--limits", file.to_str().unwrap()];
            let action = parsed(&[&["caudra", "agents"], command, &limits].concat()).unwrap();
            let mut definition =
                new_definition(CWD.to_owned(), edit(&["--model", MODEL]), true).unwrap();
            definition.limits = toml::from_str(saved).unwrap();
            let mut view = agent_in(GENERAL);
            view.revision = Some(Revision {
                agent: view.agent.id,
                revision: 1,
                definition,
                created_ms: 0,
            });
            let _server = serve(&state, &view);

            let refusal = on_hub(&state, action, &mut io::sink())
                .err()
                .map(|error| error.to_string());

            assert_eq!(refusal.is_none(), accepted, "{refusal:?}");
            assert!(refusal.is_none_or(|refusal| refusal.contains(LIMITS_IGNORED)));
        }
    }

    #[test]
    fn a_listed_agent_outside_general_is_named_with_its_space() {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_path_buf());
        let space = NewSpace {
            name: SPACE.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let database = SessionDatabase::open_state(&state).unwrap();
        let space = database.spaces().create(space, NODE).unwrap().id;
        let mut out = Vec::new();

        write_agents(
            &state,
            &[agent_in(GENERAL), agent_in(space)],
            false,
            &mut out,
        )
        .unwrap();

        let listed = String::from_utf8(out).unwrap();
        let names: Vec<&str> = listed
            .split_whitespace()
            .filter(|word| word.ends_with(ALIAS))
            .collect();
        assert_eq!(
            names,
            [format!("@{ALIAS}"), format!("@{SPACE}/{ALIAS}")],
            "{listed}"
        );
    }
}
