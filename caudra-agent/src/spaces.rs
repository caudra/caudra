//! Which space a session works in. A stored session keeps the space it is
//! stored under. A new one works where the user asked for, else in the space
//! its folder's project belongs to, else in General.

pub mod activity;
pub mod owner;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_apps::bindings::{MCP_SERVICE, granted_tool};
use caudra_config::limits::{
    CARRIER_TOOLS, EffectiveLimits, Level, LevelOwner, LimitPart, MCP_TOOL_PREFIX, Refusal,
};
use caudra_config::mcp::MCP_FILE;
use caudra_config::spaces::SpaceContext;
use caudra_config::{CODE_HOSTED_TOOLS, ToolKey, all_builtin_tool_names, is_builtin_tool};
use caudra_storage::apps::{AppBinding, AppError};
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::paths::canonicalize_clean;
use caudra_storage::project_identity::ProjectId;
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::spaces::limits::{ItemSet, Limits};
use caudra_storage::spaces::{ALL_SPACES, GENERAL, ItemKind, SpaceError};
use caudra_storage::{StateClass, StateDir};
use thiserror::Error;

use crate::agent::subagent::STRUCTURED_OUTPUT_TOOL;
use crate::agent::tool_dispatch::{SOURCE_LOCAL, SOURCE_NATIVE};
use crate::code::gateway::{GUARD_NAME_SEPARATOR, guard_name, member_call};
use crate::code::hosted::hosted_module;
use crate::code::module::ModuleDoc;
use crate::code::names::{APPS_MODULE, HISTORY_MODULE, MCP_MODULE};
use crate::code::output::{CALL_SOURCE, SOURCE_SEPARATOR};
use crate::code::{MODULE_DOCS, pstack};
use crate::learning::runner::BACKGROUND_TOOLS;
use crate::mcp::SEPARATOR;
use crate::mcp::config::{McpConfigSource, read_config};
use crate::permissions::{
    PermissionPolicyError, SpaceBlock, check_new_folder, check_picked_folder,
};
use crate::projects::{self, Folder, ProjectsError};
use crate::tools::native::report_to_parent;

/// The tools that act on this machine itself, blocked where commands may run
/// only in computers.
pub const COMPUTERS_ONLY_BLOCKS: [&str; 8] = [
    "browser:save",
    "code_intel",
    "computer:download",
    "file_apply_patch",
    "file_edit",
    "file_write",
    "pstack",
    "shell",
];
/// Those of [`COMPUTERS_ONLY_BLOCKS`] that change no file, or that have a limit
/// of their own for it.
const CHANGE_NO_FILES: [&str; 3] = ["code_intel", "pstack", "shell"];
/// Tools that no limit applies to, besides [`CARRIER_TOOLS`].
const NEVER_LIMITED: [&str; 2] = [STRUCTURED_OUTPUT_TOOL, report_to_parent::NAME];
/// How agents find and reach the tools of servers and apps. The usage of a
/// session names none of these calls.
const ROWLESS_TOOLS: [&str; 5] = [
    "apps:call",
    "mcp:read_resource",
    "mcp:resources",
    "mcp:search",
    "mcp:servers",
];
/// Where the usage of a session says a tool of a plugin came from, before the
/// name of the plugin.
const SOURCE_LUA: &str = "lua";

/// Why a session cannot start in the space it was to work in.
#[derive(Debug, Error)]
pub enum EnterError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error(transparent)]
    Project(#[from] ProjectsError),
    #[error(transparent)]
    Closed(#[from] PermissionPolicyError),
    #[error("this session works in {stored:?}; start a new session to work in {asked:?}")]
    Elsewhere { stored: String, asked: String },
    #[error(
        "the project {project:?} belongs to {home:?}; to work on it in {asked:?}, share it with that space or move it there"
    )]
    NotShared {
        project: String,
        home: String,
        asked: String,
    },
    #[error(
        "this folder looks like the project {:?} in {:?}; start a new session there, and Caudra asks whether it is",
        .0.name, .0.home
    )]
    Unconfirmed(Box<Guess>),
}

/// The project Caudra matched a folder with by itself, which the user has not
/// confirmed.
#[derive(Debug)]
pub struct Guess {
    pub folder: PathBuf,
    /// What this machine binds the folder under.
    pub local_id: String,
    pub project: ProjectId,
    pub name: String,
    /// The space the project belongs to.
    pub space: SpaceId,
    /// The path of that space.
    pub home: String,
    /// The space a session works in if the folder is another project, and its
    /// path.
    pub otherwise: (SpaceId, String),
}

impl Guess {
    /// What a session that cannot start says where nobody can be asked.
    pub fn commands(&self) -> String {
        let Self { name, home, .. } = self;
        format!(
            "this folder looks like the project {name:?} in {home:?}; start a session with `--space {home:?}` to work there, or run `caudra project unbind` if it is another project"
        )
    }
}

impl From<SessionError> for EnterError {
    fn from(error: SessionError) -> Self {
        Self::Space(error.into())
    }
}

/// Enters the space `session` works in, `asked` being the one the user chose
/// for it. Blocks on storage and on git.
pub fn enter(
    state: &StateDir,
    session: Option<SessionId>,
    asked: Option<SpaceId>,
    cwd: &Path,
) -> Result<SpaceContext, EnterError> {
    if asked == Some(ALL_SPACES) {
        return Err(SpaceError::Baseline.into());
    }
    let database = open(state)?;
    let stored = match session {
        Some(session) => database.spaces().session_space(session)?,
        None => None,
    };
    let space = match (stored, asked) {
        (Some(stored), Some(asked)) if stored != asked => {
            let tree = database.spaces().tree()?;
            return Err(EnterError::Elsewhere {
                stored: tree.path(stored),
                asked: tree.path(asked),
            });
        }
        (Some(stored), _) => stored,
        (None, asked) => space_for(state, &database, asked, cwd, None)?,
    };
    Ok(SpaceContext::enter(state, session, space)?)
}

/// Enters the space a session that exists works in: the one it is stored under,
/// else the one whoever holds it opened it in, which is `held`, else its
/// folder's. Blocks as [`enter`] does.
pub fn reenter(
    state: &StateDir,
    session: SessionId,
    held: Option<SpaceId>,
    cwd: &Path,
) -> Result<SpaceContext, EnterError> {
    match of_session(state, session, None)? {
        Some(stored) => Ok(SpaceContext::enter(state, Some(session), stored)?),
        None => enter(state, Some(session), held, cwd),
    }
}

/// The space `session` is stored under now, else the one it was `given`, for
/// a copy that is to work where its source does.
pub fn of_session(
    state: &StateDir,
    session: SessionId,
    given: Option<SpaceId>,
) -> Result<Option<SpaceId>, SpaceError> {
    Ok(open(state)?.spaces().session_space(session)?.or(given))
}

/// Whether the agents of `space` may work in `cwd`, for a session that moves
/// there. A folder new to Caudra has to be open to them already, as working in
/// it would open it. Blocks as [`enter`] does.
pub fn check_folder(space: &SpaceContext, cwd: &Path) -> Result<(), EnterError> {
    let view = space.current()?;
    if let Some(state) = space.state_dir() {
        space_for(state, &open(state)?, Some(view.space()), cwd, Some(space))?;
    }
    Ok(())
}

/// [`check_folder`] for a session that an agent starts. Where a limit keeps its
/// changes in the projects of the space, the folder has to be in one: a session
/// makes the repository it starts in a project.
pub fn check_folder_an_agent_picks(space: &SpaceContext, cwd: &Path) -> Result<(), EnterError> {
    check_picked_folder(space, &canonicalize_clean(cwd))?;
    check_folder(space, cwd)
}

/// The space a new session in `cwd` works in. A folder new to Caudra gets its
/// project only once the one around it that the user bound allows the session,
/// and the walls around `agents` too, unless the user starts the session.
fn space_for(
    state: &StateDir,
    database: &SessionDatabase,
    asked: Option<SpaceId>,
    cwd: &Path,
    agents: Option<&SpaceContext>,
) -> Result<SpaceId, EnterError> {
    let mut space = asked.unwrap_or(GENERAL);
    if !database.spaces().tree()?.is_divided() {
        return Ok(space);
    }
    let cwd = canonicalize_clean(cwd);
    let folder = Folder::of(&cwd);
    let folders = projects::bound_folders(state)?;
    let around = folders.bound_by_user(&cwd);
    let bound = around.as_ref().map(|around| (around.project, true));
    if folders.project_of(&folder.local_id).is_none() {
        space = space_among(database, asked, &folder, bound.into_iter().collect())?;
        if let Some(agents) = agents {
            check_new_folder(agents, &cwd, &folder)?;
        }
    }
    let own = projects::find(state, &cwd, space)?
        .filter(|_| !around.is_some_and(|around| around.root.starts_with(&folder.tree)))
        .map(|own| (own.project, own.confirmed));
    space_among(
        database,
        asked,
        &folder,
        own.into_iter().chain(bound).collect(),
    )
}

/// The space a session in `folder` works in, which the projects `holders` have,
/// the nearest first, each with whether the user bound it.
fn space_among(
    database: &SessionDatabase,
    asked: Option<SpaceId>,
    folder: &Folder,
    holders: Vec<(ProjectId, bool)>,
) -> Result<SpaceId, EnterError> {
    let (Some((nearest, _)), Some((outermost, bound))) = (holders.first(), holders.last()) else {
        return Ok(asked.unwrap_or(GENERAL));
    };
    let tree = database.spaces().tree()?;
    let home = |project: &ProjectId| tree.home(ItemKind::Project, &project.to_string());
    let open = match asked {
        Some(asked) => holders.iter().any(|(project, _)| {
            let project = project.to_string();
            tree.access(asked, ItemKind::Project, &project).is_some()
        }),
        None => {
            let home_of_nearest = home(nearest);
            home_of_nearest == GENERAL
                || holders
                    .iter()
                    .any(|(project, bound)| *bound && home(project) == home_of_nearest)
        }
    };
    if open {
        return Ok(asked.unwrap_or_else(|| home(nearest)));
    }
    Err(match asked {
        Some(asked) if *bound => EnterError::NotShared {
            project: project_name(database, *outermost)?,
            home: tree.path(home(outermost)),
            asked: tree.path(asked),
        },
        _ => {
            let around = if *bound { home(outermost) } else { GENERAL };
            let otherwise = asked.unwrap_or(around);
            EnterError::Unconfirmed(Box::new(Guess {
                folder: folder.tree.clone(),
                local_id: folder.local_id.clone(),
                project: *nearest,
                name: project_name(database, *nearest)?,
                space: home(nearest),
                home: tree.path(home(nearest)),
                otherwise: (otherwise, tree.path(otherwise)),
            }))
        }
    })
}

/// Every tool that comes with Caudra, as limits name it: one an agent calls
/// itself by its name, a call of a `code` module as `<module>:<call>`.
pub fn tool_names() -> impl Iterator<Item = String> {
    let own = all_builtin_tool_names()
        .into_iter()
        .filter(|name| !CODE_HOSTED_TOOLS.contains(name) && !CARRIER_TOOLS.contains(name))
        .map(str::to_owned);
    let calls = modules().flat_map(|module| {
        module
            .member_names()
            .map(|member| member_call(module, member))
    });
    own.chain(calls)
}

fn modules() -> impl Iterator<Item = &'static ModuleDoc> {
    MODULE_DOCS.iter().copied().chain([&pstack::DOC])
}

/// What this machine has besides the tools that come with Caudra.
#[derive(Debug, Default)]
pub struct InstalledNames {
    /// Each app with the tools of MCP servers it may call, as limits name them.
    pub apps: BTreeMap<String, BTreeSet<String>>,
    pub mcp_servers: BTreeSet<String>,
}

impl InstalledNames {
    /// The apps in `database`, and the MCP servers configured beside the global
    /// `config`, none when that file cannot be read.
    pub fn read(database: &SessionDatabase, config: &Path) -> Result<Self, AppError> {
        let mut apps = BTreeMap::new();
        for app in database.app_installations()? {
            let mut bindings = database.app_bindings(app.id)?;
            bindings.retain(|binding| binding.service == MCP_SERVICE);
            let tools = bindings.iter().flat_map(granted_tools).collect();
            apps.insert(app.name, tools);
        }
        let servers = read_config(&config.with_file_name(MCP_FILE), McpConfigSource::Global);
        Ok(Self {
            apps,
            mcp_servers: servers
                .ok()
                .flatten()
                .map(|servers| servers.mcp.into_keys().collect())
                .unwrap_or_default(),
        })
    }
}

/// The tools of the MCP server in `binding` that it grants an app, as limits
/// name them.
fn granted_tools(binding: &AppBinding) -> impl Iterator<Item = String> {
    let tools = binding.methods.iter().map(|method| granted_tool(method).0);
    tools.map(|tool| guard_name(MCP_MODULE, &binding.connection, tool))
}

/// Whether `limits` allow a tool besides the shell that changes files on this
/// machine.
pub fn changes_files(limits: &EffectiveLimits) -> bool {
    COMPUTERS_ONLY_BLOCKS
        .iter()
        .filter(|tool| !CHANGE_NO_FILES.contains(tool))
        .any(|tool| limits.allows(LimitPart::Tool, tool))
}

fn limits_apply_to(tool: &str) -> bool {
    !CARRIER_TOOLS.contains(&tool) && !NEVER_LIMITED.contains(&tool)
}

/// What a prompt offers to block in the space a session works in, for a call
/// limits know as `tool`. There is nothing to offer while spaces are not in use.
pub(crate) fn space_block(space: &SpaceContext, tool: &str) -> Option<SpaceBlock> {
    let view = space.held();
    let space = view.space();
    (view.tree().is_used() && limits_apply_to(tool)).then(|| SpaceBlock {
        space,
        path: view.tree().path(space),
        tool: tool.to_owned(),
    })
}

/// The names limits know `tool` by, which the usage of a session filed under
/// `source`. There is none for a tool that no limit applies to and for one that
/// is gone.
pub fn used_tool(tool: &str, source: &str, installed: &InstalledNames) -> Vec<String> {
    if !limits_apply_to(tool) {
        return Vec::new();
    }
    if let Some(module) = hosted_module(tool) {
        return vec![module.to_owned()];
    }
    let (origin, module) = match source.split_once(SOURCE_SEPARATOR) {
        Some((origin, rest)) => (origin, Some(rest)),
        None => (source, None),
    };
    match origin {
        CALL_SOURCE => used_call(tool, module, installed),
        SOURCE_LUA | SOURCE_LOCAL => vec![tool.to_owned()],
        SOURCE_NATIVE if tool_names().any(|name| name == tool) => vec![tool.to_owned()],
        _ => Vec::new(),
    }
}

/// [`used_tool`] for a `call` in a snippet, such as `history.search`. An older
/// row has no `module`, so what is installed now decides what it can have been.
fn used_call(call: &str, module: Option<&str>, installed: &InstalledNames) -> Vec<String> {
    let Some((server, member)) = call.split_once(SEPARATOR) else {
        return Vec::new();
    };
    if let Some(module) = module {
        let name = guard_name(module, server, member);
        let is_there = match module {
            MCP_MODULE => true,
            APPS_MODULE if server != APPS_MODULE => installed.apps.contains_key(server),
            _ => tool_names().any(|known| known == name),
        };
        return is_there.then_some(name).into_iter().collect();
    }
    let of_module = [server, member].join(GUARD_NAME_SEPARATOR);
    if tool_names().any(|name| name == of_module) {
        return vec![of_module];
    }
    let of_server = format!("{MCP_TOOL_PREFIX}{call}");
    if installed.apps.contains_key(server) {
        let of_app = [APPS_MODULE, call].join(GUARD_NAME_SEPARATOR);
        let shadow = installed.mcp_servers.contains(server).then_some(of_server);
        return [of_app].into_iter().chain(shadow).collect();
    }
    if modules().any(|module| module.namespace == server) {
        return Vec::new();
    }
    vec![of_server]
}

/// What a session may need although its usage does not show it: the
/// [`ROWLESS_TOOLS`], and what learning reads with.
fn unrecorded_tools() -> impl Iterator<Item = &'static str> {
    let learning = BACKGROUND_TOOLS.iter().copied();
    ROWLESS_TOOLS
        .into_iter()
        .chain(learning.filter(|tool| !CARRIER_TOOLS.contains(tool)))
        .chain([HISTORY_MODULE])
}

/// What to tell the user about each tool that `limits` name in vain. It is no
/// error, because a plugin may add one. The tools of MCP servers and apps are
/// not judged.
pub fn tool_warnings(limits: &Limits) -> Vec<String> {
    let warning = |tool| match hosted_module(tool) {
        Some(module) => {
            format!("naming the tool {tool:?} does nothing; name the module {module:?} instead")
        }
        None if CARRIER_TOOLS.contains(&tool) => {
            format!("naming the tool {tool:?} does nothing, because limits always allow it")
        }
        None => format!(
            "Caudra has no tool named {tool:?}; naming it does nothing unless a plugin adds it"
        ),
    };
    named_in_vain(limits).into_iter().map(warning).collect()
}

fn named_in_vain(limits: &Limits) -> BTreeSet<&str> {
    let named = limits.tools.iter().flat_map(ItemSet::items);
    let is_exception = matches!(limits.tools, Some(ItemSet::Except(_)));
    let unmatched = named
        .map(String::as_str)
        .filter(|name| !names_a_tool(name) || is_exception && CARRIER_TOOLS.contains(name));
    let blocked = limits.blocked.iter().map(|call| call.tool.as_str());
    let unasked = blocked.filter(
        |tool| matches!(ToolKey::parse(tool), Ok(ToolKey::Native(name)) if !is_builtin_tool(&name)),
    );
    unmatched.chain(unasked).collect()
}

fn names_a_tool(name: &str) -> bool {
    let of_an_app = name
        .strip_prefix(APPS_MODULE)
        .is_some_and(|rest| rest.starts_with(GUARD_NAME_SEPARATOR));
    if CARRIER_TOOLS.contains(&name) || name.starts_with(MCP_TOOL_PREFIX) || of_an_app {
        return true;
    }
    let only = Limits {
        tools: Some(ItemSet::Only([name.to_owned()].into())),
        ..Limits::default()
    };
    Level::new(LevelOwner::Task(String::new()), only).is_ok_and(|level| {
        let limits = EffectiveLimits::new(vec![Arc::new(level)]);
        tool_names().any(|tool| limits.allows(LimitPart::Tool, &tool))
    })
}

/// The database that holds the spaces of `state`.
pub fn open(state: &StateDir) -> Result<SessionDatabase, SessionError> {
    SessionDatabase::open_state(&state.for_class(StateClass::Persistent))
}

fn project_name(database: &SessionDatabase, project: ProjectId) -> Result<String, ProjectsError> {
    Ok(database
        .project_registry()
        .get(project)?
        .map_or_else(|| project.to_string(), |record| record.name))
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::path::PathBuf;

    use caudra_config::SkillPacks;
    use caudra_config::limits::block;
    use caudra_storage::paths::config_dir_path;
    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::spaces::Access;
    use flume::Receiver;
    use futures_lite::future;
    use serde_json::{Value, from_value, json};
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;
    use crate::agent::load_instruction_text;
    use crate::command::discover_commands;
    use crate::hold::tests::change;
    use crate::mcp::config::load_config;
    use crate::permissions::{PermissionAnswer, PermissionManager};
    use crate::tools::ToolRegistry;
    use crate::tools::native::skill::SKILLS_SUBDIR;
    use crate::tools::native::{self, skill};
    use crate::worktree::git::fixture::git;
    use crate::{AgentEvent, Envelope, StoredSession};

    pub(crate) const ACTOR: &str = "test";
    pub(crate) const OUTER: &str = "Caudra";
    pub(crate) const OTHER: &str = "Client";
    const GENERAL_NAME: &str = "General";
    pub(crate) const PROJECT: &str = "api";
    const NEW_FOLDER: &str = "website";
    const LIBRARY: &str = "library";
    const COMMIT: [&str; 9] = [
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.test",
        "commit",
        "--quiet",
        "--allow-empty",
        "--message",
        "initial",
    ];
    const MODEL: &str = "test/model";
    const NO_BASH: &str =
        "Caudra has no tool named \"bash\"; naming it does nothing unless a plugin adds it";
    const NO_SEND_MESSAGE: &str =
        "naming the tool \"send_message\" does nothing; name the module \"messaging\" instead";
    const ALWAYS_CODE: &str =
        "naming the tool \"code\" does nothing, because limits always allow it";
    const TEAM_RULE: &str = "tag the release first";
    const OWN_RULE: &str = "answer in English";
    const FED_NAME: &str = "release";
    /// What an agent gets from the folder it works in without a tool call.
    const FED: [(&str, &str); 5] = [
        ("AGENTS.md", TEAM_RULE),
        ("AGENTS.local.md", OWN_RULE),
        (
            ".caudra/skills/release/SKILL.md",
            "---\ndescription: cut a release\n---\nbody\n",
        ),
        (".caudra/commands/release.md", "cut a release"),
        (".caudra/mcp.toml", "[mcp.release]\ncommand = ['true']\n"),
    ];

    fn repository(root: PathBuf) -> PathBuf {
        fs::create_dir_all(&root).unwrap();
        git(&root, &["init", "--quiet"]);
        git(&root, &COMMIT);
        root
    }

    fn link(repository: &Path, to: PathBuf) -> PathBuf {
        let checkout = to.to_str().unwrap();
        git(
            repository,
            &["worktree", "add", "--quiet", "--detach", checkout],
        );
        to
    }

    /// Binds `folder` to a new project of `space`.
    pub(crate) fn settle(
        state: &StateDir,
        folder: &Path,
        space: SpaceId,
        decided_by: DecidedBy,
    ) -> ProjectId {
        let database = open(state).unwrap();
        let registry = database.project_registry();
        let project = registry
            .create(PROJECT, ProjectKind::Folder, LOCAL_NODE, false)
            .unwrap()
            .id;
        registry.place(project, space).unwrap();
        projects::bind(state, folder, project, decided_by).unwrap();
        project
    }

    fn furnish(folder: &Path) {
        for (file, text) in FED {
            let file = folder.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
    }

    /// Which part of [`FED`] reaches the agents of `space` that work in `folder`.
    fn fed(space: &SpaceContext, folder: &Path) -> [bool; FED.len()] {
        let instructions = load_instruction_text(folder.to_str().unwrap(), space);
        let registry = ToolRegistry::new();
        native::register_in(&registry, folder).unwrap();
        let skills = skill::allowed(&registry, space, folder);
        let commands = discover_commands(folder, &SkillPacks::default());
        let command = commands.iter().find(|command| command.name == FED_NAME);
        let (servers, _) = load_config(folder, space);
        [
            instructions.contains(TEAM_RULE),
            instructions.contains(OWN_RULE),
            skills.iter().any(|skill| skill.name == FED_NAME),
            command.unwrap().render("", space, folder).is_ok(),
            servers.mcp.contains_key(FED_NAME),
        ]
    }

    /// An agent of `space` that changes files only in the projects of its space.
    pub(crate) fn only_in_projects(space: &SpaceContext) -> SpaceContext {
        let limits = Limits {
            changes_only_in_projects: true,
            ..Limits::default()
        };
        space.with_limits(ACTOR, limits).unwrap()
    }

    pub(crate) struct Fixture {
        _directory: TempDir,
        pub(crate) state: StateDir,
        pub(crate) cwd: PathBuf,
        pub(crate) project: ProjectId,
        pub(crate) home: SpaceId,
        pub(crate) other: SpaceId,
    }

    /// Creates the space `name`.
    pub(crate) fn space(state: &StateDir, name: &str) -> SpaceId {
        let database = open(state).unwrap();
        database.spaces().made(name)
    }

    /// The tool that the prompt of `call` offers to block in General. There is
    /// no offer while spaces are not in use, and once the tool is blocked, the
    /// same call is refused. `call` answers its error, which fails the test when
    /// nobody was asked.
    pub(crate) async fn offered_block(
        state: &StateDir,
        permissions: &PermissionManager,
        events: &Receiver<Envelope>,
        call: impl AsyncFn() -> String,
    ) -> String {
        let deny = async || {
            loop {
                let event = events.recv_async().await.unwrap().event;
                if let AgentEvent::PermissionRequest(request) = event {
                    assert!(permissions.answer(&request.id, PermissionAnswer::Deny));
                    return request.presentation.space_block.clone();
                }
            }
        };
        let asked = async || {
            let unasked = async { Err::<_, String>(call().await) };
            future::or(async { Ok(deny().await) }, unasked)
                .await
                .unwrap()
        };
        assert_eq!(asked().await, None);

        change(state, GENERAL, |space| {
            space.limits.skills = Some(ItemSet::Except([LIBRARY.to_owned()].into()));
        });
        let offer = asked().await.unwrap();
        assert_eq!((offer.space, offer.path.as_str()), (GENERAL, GENERAL_NAME));

        change(state, GENERAL, |space| {
            space.limits = block(&space.limits, LimitPart::Tool, &offer.tool).unwrap();
        });
        let space = SpaceContext::enter(state, None, GENERAL).unwrap();
        let refusal = space.check(LimitPart::Tool, &offer.tool).unwrap_err();
        let asked_again = async { deny().await.unwrap().tool };
        assert_eq!(future::or(call(), asked_again).await, refusal.to_string());
        offer.tool
    }

    impl Fixture {
        /// Two spaces, one of them home to the project `decided_by` bound the
        /// working folder to.
        pub(crate) fn new(decided_by: DecidedBy) -> Self {
            crate::engine::run_in_process();
            let directory = tempdir().unwrap();
            let state = StateDir::from_path(directory.path().join("state"));
            let cwd = directory.path().join("api");
            fs::create_dir_all(&cwd).unwrap();
            let [home, other] = [OUTER, OTHER].map(|name| space(&state, name));
            let project = settle(&state, &cwd, home, decided_by);
            Self {
                _directory: directory,
                state,
                cwd,
                project,
                home,
                other,
            }
        }

        /// What an agent of `space` works in.
        pub(crate) fn context(&self, space: SpaceId) -> SpaceContext {
            SpaceContext::enter(&self.state, None, space).unwrap()
        }

        /// Gives `other` access to `item`, or takes it back.
        pub(crate) fn share(&self, kind: ItemKind, item: &str, access: Option<Access>) {
            let database = open(&self.state).unwrap();
            let spaces = database.spaces();
            spaces.share(kind, item, self.other, access, ACTOR).unwrap();
        }

        /// A plain folder inside the working folder, which the user bound to a
        /// project of the other space.
        pub(crate) fn others_inside(&self) -> PathBuf {
            let folder = self.subfolder();
            settle(&self.state, &folder, self.other, DecidedBy::Operator);
            folder
        }

        fn enter(&self, asked: Option<SpaceId>) -> Result<SpaceId, EnterError> {
            self.resume(None, asked)
        }

        /// The space a session the user starts in `folder` works in.
        fn enter_in(&self, folder: &Path, asked: Option<SpaceId>) -> Result<SpaceId, EnterError> {
            enter(&self.state, None, asked, folder).map(|context| context.held().space())
        }

        /// Whether a session of `space` may move to `folder`.
        fn check_in(&self, folder: &Path, space: SpaceId) -> Result<(), EnterError> {
            check_folder(&self.context(space), folder)
        }

        /// The space of every project there is.
        fn homes(&self) -> Vec<SpaceId> {
            let database = open(&self.state).unwrap();
            let registry = database.project_registry();
            let projects = registry.list().unwrap();
            let homes = projects.iter().map(|project| registry.home(project.id));
            homes.map(Result::unwrap).collect()
        }

        /// A plain folder inside the working folder.
        fn subfolder(&self) -> PathBuf {
            let folder = self.cwd.join(NEW_FOLDER);
            fs::create_dir(&folder).unwrap();
            folder
        }

        /// A plain folder beside the working folder.
        pub(crate) fn beside(&self) -> PathBuf {
            let folder = self.cwd.with_file_name(NEW_FOLDER);
            fs::create_dir(&folder).unwrap();
            folder
        }

        /// A plain folder of the other space, in the working folder that became a
        /// repository since.
        fn others_in_a_repository(&self) -> PathBuf {
            let folder = self.others_inside();
            repository(self.cwd.clone());
            folder
        }

        /// A repository inside the working folder.
        fn nested(&self) -> PathBuf {
            repository(self.cwd.join(LIBRARY))
        }

        /// A linked checkout inside the working folder, of a repository beside it.
        fn linked_inside(&self) -> PathBuf {
            let library = repository(self.cwd.with_file_name(LIBRARY));
            link(&library, self.cwd.join(NEW_FOLDER))
        }

        /// A linked checkout beside the working folder, of a repository inside it.
        fn linked_beside(&self) -> PathBuf {
            link(&self.nested(), self.cwd.with_file_name(NEW_FOLDER))
        }

        /// A repository inside a linked checkout of one of the same project.
        fn nested_in_linked(&self) -> PathBuf {
            let library = repository(self.cwd.with_file_name(LIBRARY));
            projects::bind(&self.state, &library, self.project, DecidedBy::Operator).unwrap();
            let linked = link(&library, self.cwd.with_file_name(NEW_FOLDER));
            repository(linked.join(LIBRARY))
        }

        /// A repository inside the working folder, whose project the other space
        /// may only read.
        fn nested_to_read(&self) -> PathBuf {
            let project = self.project.to_string();
            self.share(ItemKind::Project, &project, Some(Access::Read));
            self.nested()
        }

        /// A skill pack the user cloned.
        fn skill_pack(&self) -> PathBuf {
            let pack = self.project.to_string();
            repository(config_dir_path().unwrap().join(SKILLS_SUBDIR).join(pack))
        }

        fn resume(
            &self,
            session: Option<SessionId>,
            asked: Option<SpaceId>,
        ) -> Result<SpaceId, EnterError> {
            enter(&self.state, session, asked, &self.cwd).map(|context| context.held().space())
        }

        fn store(&self, space: SpaceId) -> SessionId {
            let mut session = StoredSession::new(MODEL, self.cwd.to_str().unwrap());
            session.set_space(Some(space));
            open(&self.state).unwrap().save(&session, None).unwrap();
            session.id
        }
    }

    #[test]
    fn a_folder_opens_in_the_space_of_its_project() {
        let fixture = Fixture::new(DecidedBy::Operator);
        assert_eq!(fixture.enter(None).unwrap(), fixture.home);
        assert_eq!(fixture.enter(Some(fixture.home)).unwrap(), fixture.home);
    }

    #[test]
    fn a_folder_nobody_confirmed_asks_before_it_opens_in_another_space() {
        let fixture = Fixture::new(DecidedBy::Auto);
        assert!(matches!(
            fixture.enter(None),
            Err(EnterError::Unconfirmed(guess)) if guess.name == PROJECT && guess.home == OUTER
        ));
        assert_eq!(fixture.enter(Some(fixture.home)).unwrap(), fixture.home);
        open(&fixture.state)
            .unwrap()
            .spaces()
            .set_home(
                ItemKind::Project,
                &fixture.project.to_string(),
                GENERAL,
                ACTOR,
            )
            .unwrap();
        assert_eq!(fixture.enter(None).unwrap(), GENERAL);
    }

    #[test_case(DecidedBy::Operator, OUTER; "the_space_of_the_folder_around_it_that_the_user_bound")]
    #[test_case(DecidedBy::Auto, GENERAL_NAME; "general")]
    fn a_folder_that_is_another_project_opens_in_the_space_the_question_names(
        around: DecidedBy,
        named: &str,
    ) {
        let fixture = Fixture::new(around);
        let folder = fixture.nested();
        settle(&fixture.state, &folder, fixture.other, DecidedBy::Auto);

        let Err(EnterError::Unconfirmed(guess)) = fixture.enter_in(&folder, None) else {
            panic!("the folder opened without a question");
        };
        projects::unbind(&fixture.state, &folder).unwrap();

        let (otherwise, path) = guess.otherwise;
        assert_eq!(path, named);
        for asked in [None, Some(otherwise)] {
            assert_eq!(fixture.enter_in(&folder, asked).unwrap(), otherwise);
        }
    }

    #[test]
    fn an_asked_space_does_not_hide_a_guess() {
        let guessed = Fixture::new(DecidedBy::Auto);
        let asked = Some(guessed.other);
        assert!(matches!(
            guessed.enter(asked),
            Err(EnterError::Unconfirmed(guess)) if guess.otherwise == (guessed.other, OTHER.to_owned())
        ));
        projects::unbind(&guessed.state, &guessed.cwd).unwrap();
        assert_eq!(guessed.enter(asked).unwrap(), guessed.other);
    }

    #[test]
    fn another_space_opens_a_folder_only_once_its_project_is_shared() {
        let fixture = Fixture::new(DecidedBy::Operator);
        assert!(matches!(
            fixture.enter(Some(fixture.other)),
            Err(EnterError::NotShared { home, asked, .. }) if home == OUTER && asked == OTHER
        ));
        open(&fixture.state)
            .unwrap()
            .spaces()
            .share(
                ItemKind::Project,
                &fixture.project.to_string(),
                fixture.other,
                Some(Access::Use),
                ACTOR,
            )
            .unwrap();
        assert_eq!(fixture.enter(Some(fixture.other)).unwrap(), fixture.other);
    }

    #[test]
    fn a_session_moves_only_where_its_space_may_work() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let checked = |space| {
            let space = SpaceContext::enter(&fixture.state, None, space).unwrap();
            check_folder(&space, &fixture.cwd)
        };
        checked(fixture.home).unwrap();
        assert!(matches!(
            checked(fixture.other),
            Err(EnterError::NotShared { home, asked, .. }) if home == OUTER && asked == OTHER
        ));
        check_folder(&SpaceContext::detached(), &fixture.cwd).unwrap();
    }

    #[test_case(Fixture::subfolder; "a_plain_folder")]
    #[test_case(Fixture::nested; "a_repository")]
    #[test_case(Fixture::linked_inside; "a_linked_checkout")]
    fn no_other_space_starts_in_a_folder_inside_one_the_user_bound(
        inside: fn(&Fixture) -> PathBuf,
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let folder = inside(&fixture);
        for space in [fixture.other, GENERAL] {
            for started in [
                fixture.enter_in(&folder, Some(space)).map(drop),
                fixture.check_in(&folder, space),
            ] {
                assert!(matches!(
                    started,
                    Err(EnterError::NotShared { project, home, .. })
                        if project == PROJECT && home == OUTER
                ));
            }
        }
        assert_eq!(projects::status(&fixture.state, &folder).unwrap(), None);
        assert_eq!(fixture.homes(), [fixture.home]);
    }

    #[test_case(Fixture::subfolder, 1; "a_plain_folder")]
    #[test_case(Fixture::nested, 2; "a_repository")]
    #[test_case(Fixture::linked_inside, 2; "a_linked_checkout")]
    fn a_folder_inside_one_the_user_bound_opens_in_its_space(
        inside: fn(&Fixture) -> PathBuf,
        projects: usize,
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let folder = inside(&fixture);

        let [new_to_caudra, known] = [(); 2].map(|()| fixture.enter_in(&folder, None).unwrap());

        assert_eq!([new_to_caudra, known], [fixture.home; 2]);
        assert_eq!(fixture.homes(), vec![fixture.home; projects]);
    }

    #[test_case(Fixture::subfolder; "a_plain_folder")]
    #[test_case(Fixture::nested; "a_repository")]
    fn a_space_that_may_use_a_project_starts_in_the_folders_inside_its_own(
        inside: fn(&Fixture) -> PathBuf,
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let folder = inside(&fixture);
        let project = fixture.project.to_string();
        fixture.share(ItemKind::Project, &project, Some(Access::Use));

        fixture.check_in(&folder, fixture.other).unwrap();
        let started = fixture.enter_in(&folder, Some(fixture.other));

        assert_eq!(started.unwrap(), fixture.other);
        assert!(fixture.homes().iter().all(|home| *home == fixture.home));
    }

    #[test]
    fn a_marker_above_a_folder_the_user_bound_does_not_take_it_over() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let above = fixture.cwd.parent().unwrap();
        projects::write_marker(above, ProjectId::generate(), false).unwrap();

        assert_eq!(fixture.enter(None).unwrap(), fixture.home);
        assert!(matches!(
            fixture.enter(Some(fixture.other)),
            Err(EnterError::NotShared { .. })
        ));
    }

    #[test_case(Fixture::nested; "inside_a_folder_caudra_matched")]
    #[test_case(Fixture::nested_to_read; "inside_one_it_may_only_read")]
    #[test_case(Fixture::linked_beside; "whose_repository_is_inside_one")]
    #[test_case(Fixture::nested_in_linked; "inside_a_linked_checkout")]
    #[test_case(Fixture::skill_pack; "among_the_skills")]
    fn only_the_user_starts_a_session_where_the_walls_are_closed(closed: fn(&Fixture) -> PathBuf) {
        let fixture = Fixture::new(DecidedBy::Auto);
        let folder = closed(&fixture);

        let moved = fixture.check_in(&folder, fixture.other);

        assert!(matches!(moved, Err(EnterError::Closed(_))));
        assert_eq!(projects::status(&fixture.state, &folder).unwrap(), None);
        let started = fixture.enter_in(&folder, Some(fixture.other));
        assert_eq!(started.unwrap(), fixture.other);
    }

    #[test_case(|state, space, folder| enter(state, None, Some(space), folder).map(drop); "a_session_starts")]
    #[test_case(|state, space, folder| check_folder(&SpaceContext::enter(state, None, space)?, folder); "a_session_moves")]
    fn a_folder_new_to_caudra_belongs_to_the_space_that_comes_first(
        open_in: fn(&StateDir, SpaceId, &Path) -> Result<(), EnterError>,
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let folder = fixture.beside();
        projects::write_marker(&folder, ProjectId::generate(), false).unwrap();

        open_in(&fixture.state, fixture.other, &folder).unwrap();

        open_in(&fixture.state, fixture.other, &folder).unwrap();
        for later in [None, Some(fixture.home)] {
            assert!(matches!(
                enter(&fixture.state, None, later, &folder),
                Err(EnterError::Unconfirmed(guess)) if guess.home == OTHER
            ));
        }
    }

    /// Whether an agent of `[home, other]` may.
    #[test_case(|fixture| fixture.cwd.clone() => [true, false]; "a_project")]
    #[test_case(Fixture::subfolder => [true, false]; "a_folder_in_it")]
    #[test_case(Fixture::nested => [true, false]; "a_repository_in_it")]
    #[test_case(Fixture::linked_beside => [false, false]; "a_checkout_beside_it_of_that_repository")]
    #[test_case(Fixture::linked_inside => [false, false]; "a_checkout_in_it_of_a_repository_beside_it")]
    #[test_case(Fixture::others_inside => [false, true]; "a_project_of_another_space_in_it")]
    #[test_case(Fixture::others_in_a_repository => [false, true]; "one_in_a_repository")]
    #[test_case(Fixture::beside => [false, false]; "a_folder_without_a_project")]
    fn an_agent_starts_sessions_only_in_the_projects_it_may_change(
        folder: fn(&Fixture) -> PathBuf,
    ) -> [bool; 2] {
        let fixture = Fixture::new(DecidedBy::Operator);
        let folder = folder(&fixture);
        [fixture.home, fixture.other].map(|space| {
            let agent = only_in_projects(&fixture.context(space));
            check_folder_an_agent_picks(&agent, &folder).is_ok()
        })
    }

    #[test]
    fn a_repository_is_a_project_once_the_user_works_there_and_not_an_agent() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let agent = only_in_projects(&fixture.context(fixture.home));
        let folder = repository(fixture.cwd.with_file_name(LIBRARY));

        let refused = check_folder_an_agent_picks(&agent, &folder).unwrap_err();

        assert!(matches!(
            agent.refusal_in(&refused.to_string()),
            Some(Refusal::OutsideProjects { .. })
        ));
        assert_eq!(projects::status(&fixture.state, &folder).unwrap(), None);
        check_folder(&agent, &folder).unwrap();
        check_folder_an_agent_picks(&agent, &folder).unwrap();
    }

    #[test]
    fn an_agent_starts_sessions_only_in_projects_while_general_is_the_only_space() {
        crate::engine::run_in_process();
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().join("state"));
        let folder = repository(directory.path().join(LIBRARY));
        let general = enter(&state, None, None, &folder).unwrap();
        let agent = only_in_projects(&general);
        let started = || check_folder_an_agent_picks(&agent, &folder);

        check_folder_an_agent_picks(&general, &folder).unwrap();
        assert!(matches!(started(), Err(EnterError::Closed(_))));
        settle(&state, &folder, GENERAL, DecidedBy::Operator);
        started().unwrap();
    }

    #[test]
    fn a_stored_session_keeps_its_space() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let session = Some(fixture.store(fixture.other));
        assert_eq!(fixture.resume(session, None).unwrap(), fixture.other);
        assert!(matches!(
            fixture.resume(session, Some(fixture.home)),
            Err(EnterError::Elsewhere { stored, asked }) if stored == OTHER && asked == OUTER
        ));
    }

    #[test_case(ALL_SPACES; "the_baseline")]
    #[test_case(SpaceId::from_bytes([7; 16]); "a_space_that_is_gone")]
    fn no_session_starts_where_no_work_happens(asked: SpaceId) {
        let fixture = Fixture::new(DecidedBy::Operator);
        assert!(fixture.enter(Some(asked)).is_err());
    }

    #[test_case(json!({"tools": {"only": ["shell", "file_*", "computer", "history:search", "models:structured", "code"]}}), &[]; "tools_modules_calls_and_patterns")]
    #[test_case(json!({"tools": {"except": ["mcp:github", "apps:builds"]}}), &[]; "what_only_this_machine_has")]
    #[test_case(json!({"tools": {"except": ["shell", "bash"]}}), &[NO_BASH]; "a_wrong_name")]
    #[test_case(json!({"tools": {"except": ["send_message"]}}), &[NO_SEND_MESSAGE]; "the_tool_behind_a_module")]
    #[test_case(json!({"tools": {"except": ["code"]}}), &[ALWAYS_CODE]; "a_tool_that_carries_others")]
    #[test_case(json!({"blocked": [{"tool": "bash", "scope": "git push *"}, {"tool": "github.*", "scope": "*"}, {"tool": "send_message", "scope": "*"}]}), &[NO_BASH]; "a_blocked_call_of_no_tool")]
    fn limits_that_name_a_tool_in_vain_are_told(limits: Value, warnings: &[&str]) {
        assert_eq!(tool_warnings(&from_value(limits).unwrap()), warnings);
    }

    #[test]
    fn computers_only_blocks_names_that_exist() {
        let tools = COMPUTERS_ONLY_BLOCKS.map(str::to_owned).into();
        let limits = Limits {
            tools: Some(ItemSet::Except(tools)),
            ..Limits::default()
        };
        assert_eq!(tool_warnings(&limits), Vec::<String>::new());
    }

    #[test_case(&CHANGE_NO_FILES, false; "none_that_does")]
    #[test_case(&["file_edit"], true; "one_that_edits")]
    #[test_case(&["browser"], true; "one_with_a_call_that_saves")]
    fn a_space_changes_files_with_the_tools_it_has(only: &[&str], changes: bool) {
        let tools = only.iter().map(|tool| (*tool).to_owned()).collect();
        let limits = Limits {
            tools: Some(ItemSet::Only(tools)),
            ..Limits::default()
        };
        let level = Level::new(LevelOwner::Task(String::new()), limits).unwrap();
        let limits = EffectiveLimits::new(vec![Arc::new(level)]);
        assert_eq!(changes_files(&limits), changes);
    }

    #[test_case("batch", "native:workcell", &[]; "a_carrier")]
    #[test_case(STRUCTURED_OUTPUT_TOOL, SOURCE_LOCAL, &[]; "what_no_limit_applies_to")]
    #[test_case("image_generate", CALL_SOURCE, &["image"]; "a_tool_behind_a_module")]
    #[test_case("history.search", CALL_SOURCE, &["history:search"]; "a_module_call")]
    #[test_case("history.gone", CALL_SOURCE, &[]; "a_module_call_that_is_gone")]
    #[test_case("builds.run", CALL_SOURCE, &["apps:builds.run"]; "an_app")]
    #[test_case("lab.run", CALL_SOURCE, &["apps:lab.run", "mcp:lab.run"]; "an_app_named_like_a_server")]
    #[test_case("lab.run", "code:apps", &["apps:lab.run"]; "a_call_of_the_app_of_two_named_alike")]
    #[test_case("lab.run", "code:mcp", &["mcp:lab.run"]; "a_call_of_the_server_of_two_named_alike")]
    #[test_case("history.search", "code:mcp", &["mcp:history.search"]; "a_server_named_like_a_module")]
    #[test_case("history.search", "code:history", &["history:search"]; "a_module_call_that_names_its_module")]
    #[test_case("history.gone", "code:history", &[]; "a_module_call_that_is_gone_since")]
    #[test_case("gone.run", "code:apps", &[]; "an_app_that_is_gone")]
    #[test_case("github.list_issues", CALL_SOURCE, &["mcp:github.list_issues"]; "a_server_only_a_project_has")]
    #[test_case("deploy", "lua:ship", &["deploy"]; "a_plugin")]
    #[test_case("shell", "native:workcell", &["shell"]; "a_tool_of_caudra")]
    #[test_case("bash", "native:caudra", &[]; "a_tool_that_is_gone")]
    #[test_case("lookup", SOURCE_LOCAL, &["lookup"]; "a_tool_of_one_agent")]
    #[test_case("github__list_issues", "unknown", &[]; "an_old_name_of_a_servers_tool")]
    fn recorded_names_become_names_of_limits(tool: &str, source: &str, names: &[&str]) {
        let installed = InstalledNames {
            apps: ["builds", "lab"]
                .map(|app| (app.to_owned(), BTreeSet::new()))
                .into(),
            mcp_servers: ["lab".to_owned()].into(),
        };
        assert_eq!(used_tool(tool, source, &installed), names);
    }

    #[test_case("shell", true; "a_tool")]
    #[test_case("batch", false; "not_a_carrier")]
    #[test_case(STRUCTURED_OUTPUT_TOOL, false; "not_what_no_limit_applies_to")]
    fn a_prompt_offers_only_tools_that_a_limit_can_block(tool: &str, offered: bool) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let context = fixture.context(fixture.home);
        assert_eq!(space_block(&context, tool).is_some(), offered);
    }

    #[test]
    fn names_without_a_row_are_known_tools() {
        let known: Vec<_> = tool_names().collect();
        for name in unrecorded_tools() {
            let call = format!("{name}{GUARD_NAME_SEPARATOR}");
            let is_known = |tool: &String| tool == name || tool.starts_with(&call);
            assert!(known.iter().any(is_known), "{name}");
        }
    }

    #[test]
    fn nobody_looks_for_a_project_before_spaces_are_used() {
        crate::engine::run_in_process();
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().join("state"));
        let context = enter(&state, None, None, directory.path()).unwrap();
        assert_eq!(context.held().space(), GENERAL);
        assert_eq!(projects::status(&state, directory.path()).unwrap(), None);
    }

    #[test]
    fn a_folder_feeds_a_session_only_while_it_is_open_to_its_space() {
        let fixture = Fixture::new(DecidedBy::Operator);
        let project = fixture.project.to_string();
        let context = fixture.context(fixture.other);
        furnish(&fixture.cwd);
        let shared = |access| {
            fixture.share(ItemKind::Project, &project, access);
            fed(&context, &fixture.cwd)
        };
        assert_eq!(shared(Some(Access::Read)), [true; FED.len()]);
        assert_eq!(shared(None), [false; FED.len()]);
    }

    #[test]
    fn a_folder_feeds_every_session_before_spaces_are_used() {
        crate::engine::run_in_process();
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().join("state"));
        let context = enter(&state, None, None, directory.path()).unwrap();
        furnish(directory.path());
        assert_eq!(fed(&context, directory.path()), [true; FED.len()]);
    }
}
