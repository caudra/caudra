//! Which space a session works in. A stored session keeps the space it is
//! stored under. A new one works where the user asked for, else in the space
//! its folder's project belongs to, else in General.

pub mod owner;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_config::limits::{
    CARRIER_TOOLS, EffectiveLimits, Level, LevelOwner, LimitPart, MCP_TOOL_PREFIX, Refusal,
};
use caudra_config::mcp::MCP_FILE;
use caudra_config::spaces::SpaceContext;
use caudra_config::{CODE_HOSTED_TOOLS, ToolKey, all_builtin_tool_names, is_builtin_tool};
use caudra_storage::apps::AppError;
use caudra_storage::id::{SessionId, SpaceId};
use caudra_storage::project_identity::{ProjectId, ProjectMatch};
use caudra_storage::sessions::{SessionDatabase, SessionError};
use caudra_storage::spaces::limits::{ItemSet, Limits};
use caudra_storage::spaces::{ALL_SPACES, GENERAL, ItemKind, SpaceError};
use caudra_storage::{StateClass, StateDir};
use thiserror::Error;

use crate::agent::subagent::STRUCTURED_OUTPUT_TOOL;
use crate::agent::tool_dispatch::{SOURCE_LOCAL, SOURCE_NATIVE};
use crate::code::gateway::{GUARD_NAME_SEPARATOR, member_call};
use crate::code::hosted::hosted_module;
use crate::code::module::ModuleDoc;
use crate::code::names::APPS_MODULE;
use crate::code::output::CALL_SOURCE;
use crate::code::{MODULE_DOCS, pstack};
use crate::mcp::SEPARATOR;
use crate::mcp::config::{McpConfigSource, read_config};
use crate::projects::{self, ProjectsError};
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
/// Tools that no limit applies to, besides [`CARRIER_TOOLS`].
const NEVER_LIMITED: [&str; 2] = [STRUCTURED_OUTPUT_TOOL, report_to_parent::NAME];
/// Where the usage of a session says a tool came from, before the name of its
/// plugin or owner.
const SOURCE_LUA: &str = "lua";
const SOURCE_SEPARATOR: char = ':';

/// Why a session cannot start in the space it was to work in.
#[derive(Debug, Error)]
pub enum EnterError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Space(#[from] SpaceError),
    #[error(transparent)]
    Project(#[from] ProjectsError),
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
        "this folder looks like the project {:?} in {:?}; start a session with `--space {:?}` to work there, or run `caudra project unbind` if it is another project",
        .0.name, .0.home, .0.home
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
        (None, asked) => space_for(state, &database, asked, cwd)?,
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
    let space = of_session(state, session, held)?;
    enter(state, Some(session), space, cwd)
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
/// there. Blocks as [`enter`] does.
pub fn check_folder(space: &SpaceContext, cwd: &Path) -> Result<(), EnterError> {
    let view = space.current()?;
    if let Some(state) = space.state_dir() {
        space_for(state, &open(state)?, Some(view.space()), cwd)?;
    }
    Ok(())
}

/// The space a new session in `cwd` works in. A project that is created for the
/// folder belongs to that space.
fn space_for(
    state: &StateDir,
    database: &SessionDatabase,
    asked: Option<SpaceId>,
    cwd: &Path,
) -> Result<SpaceId, EnterError> {
    let spaces = database.spaces();
    let wanted = asked.unwrap_or(GENERAL);
    if !spaces.tree()?.is_used() {
        return Ok(wanted);
    }
    let Some(ProjectMatch {
        project, confirmed, ..
    }) = projects::find(state, cwd, wanted)?
    else {
        return Ok(wanted);
    };
    let tree = spaces.tree()?;
    let item = project.to_string();
    let home = tree.home(ItemKind::Project, &item);
    let open = match asked {
        Some(asked) => tree.access(asked, ItemKind::Project, &item).is_some(),
        None => confirmed || home == GENERAL,
    };
    if open {
        return Ok(asked.unwrap_or(home));
    }
    let name = project_name(database, project)?;
    let path = tree.path(home);
    Err(match asked {
        Some(asked) if confirmed => EnterError::NotShared {
            project: name,
            home: path,
            asked: tree.path(asked),
        },
        _ => {
            let (folder, local_id) = projects::checkout_of(cwd);
            EnterError::Unconfirmed(Box::new(Guess {
                folder,
                local_id,
                project,
                name,
                space: home,
                home: path,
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
    pub apps: BTreeSet<String>,
    pub mcp_servers: BTreeSet<String>,
}

impl InstalledNames {
    /// The apps in `database`, and the MCP servers configured beside the global
    /// `config`, none when that file cannot be read.
    pub fn read(database: &SessionDatabase, config: &Path) -> Result<Self, AppError> {
        let apps = database.app_installations()?;
        let servers = read_config(&config.with_file_name(MCP_FILE), McpConfigSource::Global);
        Ok(Self {
            apps: apps.into_iter().map(|app| app.name).collect(),
            mcp_servers: servers
                .ok()
                .flatten()
                .map(|servers| servers.mcp.into_keys().collect())
                .unwrap_or_default(),
        })
    }
}

/// The names limits know `tool` by, which the usage of a session filed under
/// `source`. There is none for a tool that no limit applies to and for one that
/// is gone.
pub fn used_tool(tool: &str, source: &str, installed: &InstalledNames) -> Vec<String> {
    if CARRIER_TOOLS.contains(&tool) || NEVER_LIMITED.contains(&tool) {
        return Vec::new();
    }
    if let Some(module) = hosted_module(tool) {
        return vec![module.to_owned()];
    }
    let origin = source.split(SOURCE_SEPARATOR).next().unwrap_or_default();
    match origin {
        CALL_SOURCE => used_call(tool, installed),
        SOURCE_LUA | SOURCE_LOCAL => vec![tool.to_owned()],
        SOURCE_NATIVE if tool_names().any(|name| name == tool) => vec![tool.to_owned()],
        _ => Vec::new(),
    }
}

/// [`used_tool`] for a `call` in a snippet, such as `history.search`.
fn used_call(call: &str, installed: &InstalledNames) -> Vec<String> {
    let Some((server, member)) = call.split_once(SEPARATOR) else {
        return Vec::new();
    };
    let of_module = [server, member].join(GUARD_NAME_SEPARATOR);
    if tool_names().any(|name| name == of_module) {
        return vec![of_module];
    }
    let of_server = format!("{MCP_TOOL_PREFIX}{call}");
    if installed.apps.contains(server) {
        let of_app = [APPS_MODULE, call].join(GUARD_NAME_SEPARATOR);
        let shadow = installed.mcp_servers.contains(server).then_some(of_server);
        return [of_app].into_iter().chain(shadow).collect();
    }
    if modules().any(|module| module.namespace == server) {
        return Vec::new();
    }
    vec![of_server]
}

/// What to tell the user about each tool that `limits` name in vain. It is no
/// error, because a plugin may add one. The tools of MCP servers and apps are
/// not judged.
pub fn tool_warnings(limits: &Limits) -> Vec<String> {
    let warning = |tool| match hosted_module(tool) {
        Some(module) => {
            format!("naming the tool {tool:?} does nothing; name the module {module:?} instead")
        }
        None => format!(
            "Caudra has no tool named {tool:?}; naming it does nothing unless a plugin adds it"
        ),
    };
    unknown_tools(limits).into_iter().map(warning).collect()
}

fn unknown_tools(limits: &Limits) -> BTreeSet<&str> {
    let named = limits.tools.iter().flat_map(ItemSet::items);
    let unmatched = named.map(String::as_str).filter(|name| !names_a_tool(name));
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

    use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
    use caudra_storage::spaces::{Access, NewSpace};
    use serde_json::{Value, from_value, json};
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::*;
    use crate::StoredSession;

    const ACTOR: &str = "test";
    pub(crate) const OUTER: &str = "Caudra";
    pub(crate) const OTHER: &str = "Client";
    pub(crate) const PROJECT: &str = "api";
    const NEW_FOLDER: &str = "website";
    const MODEL: &str = "test/model";
    const NO_BASH: &str =
        "Caudra has no tool named \"bash\"; naming it does nothing unless a plugin adds it";
    const NO_SEND_MESSAGE: &str =
        "naming the tool \"send_message\" does nothing; name the module \"messaging\" instead";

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
        let space = NewSpace {
            name: name.to_owned(),
            parent: ALL_SPACES,
            limits: Limits::default(),
            default_mode: None,
        };
        let database = open(state).unwrap();
        database.spaces().create(space, ACTOR).unwrap().id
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
            let database = open(&state).unwrap();
            let project = database
                .project_registry()
                .create(PROJECT, ProjectKind::Folder, LOCAL_NODE, false)
                .unwrap()
                .id;
            projects::bind(&state, &cwd, project, decided_by).unwrap();
            let [home, other] = [OUTER, OTHER].map(|name| space(&state, name));
            database
                .spaces()
                .set_home(ItemKind::Project, &project.to_string(), home, ACTOR)
                .unwrap();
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

        fn enter(&self, asked: Option<SpaceId>) -> Result<SpaceId, EnterError> {
            self.resume(None, asked)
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

    #[test]
    fn an_asked_space_does_not_hide_a_guess() {
        let guessed = Fixture::new(DecidedBy::Auto);
        let asked = Some(guessed.other);
        assert!(matches!(
            guessed.enter(asked),
            Err(EnterError::Unconfirmed(_))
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

    #[test_case(|state, space, folder| enter(state, None, Some(space), folder).map(drop); "a_session_starts")]
    #[test_case(|state, space, folder| check_folder(&SpaceContext::enter(state, None, space)?, folder); "a_session_moves")]
    fn a_folder_new_to_caudra_belongs_to_the_space_that_comes_first(
        open_in: fn(&StateDir, SpaceId, &Path) -> Result<(), EnterError>,
    ) {
        let fixture = Fixture::new(DecidedBy::Operator);
        let folder = fixture.cwd.with_file_name(NEW_FOLDER);
        fs::create_dir(&folder).unwrap();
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

    #[test_case(json!({"tools": {"only": ["shell", "file_*", "computer", "history:search", "code"]}}), &[]; "tools_modules_calls_and_patterns")]
    #[test_case(json!({"tools": {"except": ["mcp:github", "apps:builds"]}}), &[]; "what_only_this_machine_has")]
    #[test_case(json!({"tools": {"except": ["shell", "bash"]}}), &[NO_BASH]; "a_wrong_name")]
    #[test_case(json!({"tools": {"except": ["send_message"]}}), &[NO_SEND_MESSAGE]; "the_tool_behind_a_module")]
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

    #[test_case("batch", "native:workcell", &[]; "a_carrier")]
    #[test_case(STRUCTURED_OUTPUT_TOOL, SOURCE_LOCAL, &[]; "what_no_limit_applies_to")]
    #[test_case("image_generate", CALL_SOURCE, &["image"]; "a_tool_behind_a_module")]
    #[test_case("history.search", CALL_SOURCE, &["history:search"]; "a_module_call")]
    #[test_case("history.gone", CALL_SOURCE, &[]; "a_module_call_that_is_gone")]
    #[test_case("builds.run", CALL_SOURCE, &["apps:builds.run"]; "an_app")]
    #[test_case("lab.run", CALL_SOURCE, &["apps:lab.run", "mcp:lab.run"]; "an_app_named_like_a_server")]
    #[test_case("github.list_issues", CALL_SOURCE, &["mcp:github.list_issues"]; "a_server_only_a_project_has")]
    #[test_case("deploy", "lua:ship", &["deploy"]; "a_plugin")]
    #[test_case("shell", "native:workcell", &["shell"]; "a_tool_of_caudra")]
    #[test_case("bash", "native:caudra", &[]; "a_tool_that_is_gone")]
    #[test_case("lookup", SOURCE_LOCAL, &["lookup"]; "a_tool_of_one_agent")]
    #[test_case("github__list_issues", "unknown", &[]; "an_old_name_of_a_servers_tool")]
    fn recorded_names_become_names_of_limits(tool: &str, source: &str, names: &[&str]) {
        let installed = InstalledNames {
            apps: ["builds", "lab"].map(str::to_owned).into(),
            mcp_servers: ["lab".to_owned()].into(),
        };
        assert_eq!(used_tool(tool, source, &installed), names);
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
}
