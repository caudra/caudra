//! Apps as a host module: every installed app a namespace whose tools are async methods, beside
//! the `apps` namespace that drafts, checks, publishes and inspects them.
//!
//! A tool call asks as `app:<app>.<tool>` under the `code` tool, and its `read_only` header
//! decides plan and read-only modes. Each app is bound to the revision active when the run
//! started, so a call refuses an app published again since. Builtin modules and MCP
//! servers keep their names: an app whose name one of them holds stays reachable only through
//! `apps.call`.
//!
//! An agent sees the apps of its space and the ones shared with it, and is told the same of any
//! other app as of one nobody installed. What it calls runs within the limits of both spaces,
//! and its own pays.

use std::cell::LazyCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use caudra_apps::bindings::{
    self, BindingError, Holder, MCP_SERVICE, McpServer, Plan, SESSION_SERVICE,
};
use caudra_apps::meta::{McpRole, is_messaging_name, messaging_target};
use caudra_apps::{
    AppMeta, Apps, Bundle, Caller, Installed, InvokeError, MAX_RUNS_PAGE, Revision, ToolSpec,
    TrialState, TriggerKind, TriggerSpec, parse_app, run_tests, validate_dir,
};
use caudra_config::limits::Refusal;
use caudra_config::spaces::SpaceContext;
use caudra_config::{PermissionsConfig, ToolKey};
use caudra_storage::StateDir;
use caudra_storage::apps::{AppBinding, AppError, Principal, RunRecord, SourceUse};
use caudra_storage::auth::now_millis;
use caudra_storage::id::{AppRunId, SessionRef, SpaceId};
use caudra_storage::spaces::{Access, ItemKind};
use serde_json::{Map, Value, json};
use similar::TextDiff;
use tracing::warn;
use workcell_js_runtime::{canonical_json, sha256_hex};

use super::app_tabs::{self, Opening, page_url};
use super::args::{bind, count, required_text, text};
use super::gateway::Permission;
use super::js::GONE;
use super::module::{
    CallFailure, CallRun, Declaration, HostCallPlan, HostModule, MemberDoc, ModuleDoc, Prepared,
    Reach,
};
use super::names::{APPS_MODULE, is_reserved};
use super::output::CodeCall;
use super::runner::{ErrorCode, ScriptCall, ScriptError, ScriptErrorKind, ScriptName};
use super::types::{Fallback, Param, Type};
use crate::apps::health::{Dependencies, assessments};
use crate::apps::held::SpaceConnections;
use crate::apps::host::{AgentAppHost, SecretSources};
use crate::apps::mcp::{self, DISCOVERY_TIMEOUT, McpPool};
use crate::apps::{Connections, connections, decisions_target, embeddings_target, shared};
use crate::cancel::CancelToken;
use crate::mcp::code::signature::{namespace_declaration, signature};
use crate::mcp::code::view::ToolView;
use crate::mcp::output::{McpBlock, McpOutput};
use crate::peers::{PeerSession, handle_address};
use crate::permissions::{
    PermissionExecutorKind, PermissionManager, PermissionResource, PermissionResourceAccess,
    PermissionResourceKind, PermissionRisk, PermissionSubject, PromptReason, UnaskedStanding,
};
use crate::scratch;
use crate::secrets::scope::SpaceShellEnv;
use crate::tools::native::peers;
use crate::tools::registry::{PermissionIntent, PermissionScopes, ToolError};
use crate::tools::{CODE_TOOL_NAME, ToolContext, ToolFailure, native};

const NO_STATE: &str = "apps are unavailable: Caudra has no state directory";
const NO_UI: &str = "has no UI: add ui/index.tsx and publish it again.";
const TOO_LITTLE_ACCESS: &str =
    "is shared with this space, but this call needs more than the share allows.";
const URL_FIELD: &str = "url";
const NO_SCRATCH: &str = "apps.checkout() needs a scratch directory, and this session has none";
/// The interface an app's namespace is typed as, inside the namespace's own declarations.
const APP_INTERFACE: &str = "App";
const APP_RESOURCE: &str = "app";
const APP_SCOPE_PREFIX: &str = "app:";
const CHECKOUTS_DIR: &str = "apps";
const NOT_A_CHECKOUT_DIR: &str = "is not a directory of its own, such as a link elsewhere, so apps.checkout() writes nothing there";
/// Separates a bundled pack from its app in a checkout's name, as in `pstack/benny`.
const BUNDLED_SEPARATOR: char = '/';
const BUNDLED_REVISION: &str = "is a bundled app, which has no revisions: check it out without one";
const NO_BUNDLED_APP: &str = "names no bundled app. The bundled apps are";
const SHORT_DIGEST: usize = 12;
const MAX_CHECKOUTS: usize = 100;
const DEFAULT_LOGS: usize = 20;
const BINDING_APP: &str = "app";
const BINDING_REVISION: &str = "revision";
const BUILTIN: &str = "builtin";
const DIFF_CONTEXT: usize = 3;
const MAX_DIFF_LINES: usize = 200;
const MAX_DIFF_BYTES: usize = 16 * 1024;
const MAX_DIFF_LINE_BYTES: usize = 400;
const ACTIVE_SOURCE: &str = "active/app.ts";
const DRAFT_SOURCE: &str = "draft/app.ts";
const TARGET_SOURCE: &str = "target/app.ts";
const MCP: &str = "mcp";
/// How a prompt line that changes what an app may reach starts.
const CHANGE_MARKS: [char; 3] = ['+', '-', '~'];
/// Why a trigger's handler did not run where a rule would ask: no one is there to answer.
pub const TRIGGER_ASKED: &str = "a trigger cannot wait for an answer, and a rule asks before";
/// What a prompt calls a directory trigger handlers may open sessions under.
const SESSION_ROOT: &str = "sessions under";
const SESSION_TARGET: &str = "messages to session";
const FINISHED_HANDLER: &str =
    "handler on_commission_finished (runs when a commissioned session ends its first turn)";
const NOTIFY: &str = "notifications to your devices";
const DECISIONS: &str = "decisions";
const MODELS: &str = "models of your accounts";
const EMBEDDINGS: &str = "embeddings";
const SYSTEM_ZONE: &str = "the system time zone";

const LIST: &str = "list";
const HEALTH_FIELD: &str = "health";
const REASONS_FIELD: &str = "reasons";
const CHECKOUT: &str = "checkout";
const VALIDATE: &str = "validate";
const TEST: &str = "test";
const TRY: &str = "try";
const PUBLISH: &str = "publish";
const ROLLBACK: &str = "rollback";
const BIND: &str = "bind";
const LOGS: &str = "logs";
const CALL: &str = "call";
const OPEN: &str = "open";

const NAME_PARAM: &str = "name";
const DIR_PARAM: &str = "dir";
const TOOL_PARAM: &str = "tool";
const INPUT_PARAM: &str = "input";
const REVISION_PARAM: &str = "revision";
const EXPECTED_PARAM: &str = "expected";
const LIMIT_PARAM: &str = "limit";
const BEFORE_PARAM: &str = "before";
const CONNECTIONS_PARAM: &str = "connections";
const ROLE_PARAM: &str = "role";
const CONNECTION_PARAM: &str = "connection";
const MCP_PARAM: &str = MCP;
const CHECKOUT_PARAMS: &[&str] = &[NAME_PARAM, REVISION_PARAM];
const DIR_PARAMS: &[&str] = &[DIR_PARAM];
const TRY_PARAMS: &[&str] = &[DIR_PARAM, TOOL_PARAM, INPUT_PARAM];
const PUBLISH_PARAMS: &[&str] = &[DIR_PARAM, EXPECTED_PARAM, CONNECTIONS_PARAM, MCP_PARAM];
const BIND_PARAMS: &[&str] = &[NAME_PARAM, ROLE_PARAM, CONNECTION_PARAM];
const ROLLBACK_PARAMS: &[&str] = &[NAME_PARAM, REVISION_PARAM];
const LOGS_PARAMS: &[&str] = &[NAME_PARAM, LIMIT_PARAM, BEFORE_PARAM];
const CALL_PARAMS: &[&str] = &[NAME_PARAM, TOOL_PARAM, INPUT_PARAM];
const OPEN_PARAMS: &[&str] = &[NAME_PARAM];

const NAME: Param = Param::required(NAME_PARAM, Type::Str, "The app's name.");
const DIR: Param = Param::required(
    DIR_PARAM,
    Type::Str,
    "The draft directory, absolute or relative to the project.",
);
const INPUT: Param = Param::positional(
    INPUT_PARAM,
    Type::Dict,
    Fallback::Null,
    "The tool's input object, `{}` when left out.",
);

pub static DOC: ModuleDoc = ModuleDoc {
    cues: &["app", "apps", "publish"],
    namespace: APPS_MODULE,
    reach: Reach::External {
        exempt: &[VALIDATE, TEST, OPEN],
    },
    summary: "`apps`: TypeScript tools with durable state that you write and publish, each app a namespace; drafts, tests, publish, run logs",
    page: "apps: published bundles of TypeScript tools with durable state. Each installed app is a namespace whose tools take one input object: `await standup.add_note({ text: \"ship it\" })`. Load the `caudra-app-dev` skill before writing or changing an app.\n\
A draft is a directory holding `app.ts` and optional `tests/*.json`. Check it with `validate` and `test`, then `publish` it. Publishing binds each role in `meta.uses.connections` to one of the user's connections, and `bind` changes a binding. Each tool call asks permission as `app:<app>.<tool>`. A `read_only` tool may run in plan mode. A run calls each app at the revision it started with, and refuses the call once the app was published again.\n\
An app whose name a builtin module or an MCP server holds is shadowed: `list()` flags it, and `call()` still reaches it.",
    members: &[
        MemberDoc {
            name: LIST,
            params: &[],
            returns: Type::List(&Type::Dict),
            replay_safe: true,
            read_first: false,
            page: "Lists the installed apps as `{name, description, revision, published_at, tools, uses, shadowed_by, health, reasons}`. Each tool has `name`, `description`, `read_only` and `destructive`, and `shadowed_by` is `\"builtin\"`, `\"mcp\"` or null. `health` is `failing`, `unknown`, `needs_setup`, `limited`, `paused` or `ok`, as the Apps page shows it, and `reasons` lists what is behind it, each with its `kind`.",
        },
        MemberDoc {
            name: CHECKOUT,
            params: &[
                Param::required(
                    NAME_PARAM,
                    Type::Str,
                    "The app's name, or a bundled app such as `pstack/benny`.",
                ),
                Param::positional(
                    REVISION_PARAM,
                    Type::Str,
                    Fallback::Null,
                    "A revision digest or its prefix; the active revision when left out.",
                ),
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Writes a revision into a new directory under the scratch directory to edit as a draft, and returns `{dir, revision}`. A bundled app, `pstack/benny` or `pstack/watch_pr`, is written as pstack ships it, and `revision` is the active revision of the installed app of that name, or null. Its pstack page says what to fill in before you publish it.",
        },
        MemberDoc {
            name: VALIDATE,
            params: &[DIR],
            returns: Type::Dict,
            replay_safe: true,
            read_first: false,
            page: "Parses the draft's header, type-checks `app.ts` and parses its tests. Returns `{ok, meta, diagnostics}`, each diagnostic with its file, line, column and message.",
        },
        MemberDoc {
            name: TEST,
            params: &[DIR],
            returns: Type::Dict,
            replay_safe: true,
            read_first: false,
            page: "Runs the draft's `tests/*.json` offline, with scripted HTTP answers and a fixed clock. A test that names a `trigger` runs its handler on a made-up event. Returns `{passed, failed, results}`, each result with its name and failures.",
        },
        MemberDoc {
            name: TRY,
            params: &[
                DIR,
                Param::required(TOOL_PARAM, Type::Str, "A read-only tool of the draft."),
                INPUT,
            ],
            returns: Type::Dict,
            replay_safe: true,
            read_first: false,
            page: "Runs a read-only tool of the draft for real and records nothing. It reads the installed app's state only when the draft has that app's name and could be published under it, and starts from an empty state otherwise. It never gets secret values or reaches a connection. It asks first. Returns `{result, effects, logs}`.",
        },
        MemberDoc {
            name: PUBLISH,
            params: &[
                DIR,
                Param::optional(
                    EXPECTED_PARAM,
                    Type::Nullable(&Type::Str),
                    Fallback::Null,
                    "The revision that must still be active, null for a new app. Without it, the revision active when the call is made.",
                ),
                Param::optional(
                    CONNECTIONS_PARAM,
                    Type::Dict,
                    Fallback::Null,
                    "The connection for each role, by id or label: `{ tracker: \"<id or label>\" }`.",
                ),
                Param::optional(
                    MCP_PARAM,
                    Type::Dict,
                    Fallback::Null,
                    "The MCP server for each role in `meta.uses.mcp`, by name: `{ tracker: \"linear\" }`.",
                ),
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Validates the draft and makes it the app's active revision. Each role in `meta.uses.connections` keeps its connection while its service stays the same. A new role gets the only connection of its service, or the one `connections` names when there are several. With no connection of a service, the publish is refused until the user connects one on the web UI's Integrations page. Each role in `meta.uses.mcp` gets the MCP server `mcp` names, else the one its header names, else the one it had, else the server of its name, from the global mcp.toml or the hub; the publish starts it to list its tools, and grants each declared tool, as a write unless the server says it only reads. The prompt shows the previous and new revisions, the capability changes, the connection each role uses and the methods it may send, and a diff of `app.ts`. Like any write, it follows the permission rules: YOLO and an allow rule naming the app skip it. Refused in plan mode, and for a name a builtin module or an MCP server holds. Returns `{name, revision, previous, connections}`.",
        },
        MemberDoc {
            name: ROLLBACK,
            params: &[
                NAME,
                Param::required(
                    REVISION_PARAM,
                    Type::Str,
                    "A digest or prefix from the app's history.",
                ),
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Makes an earlier revision active again after asking, as a publish does. Refused when another revision became active since. Returns `{name, revision, previous}`.",
        },
        MemberDoc {
            name: BIND,
            params: &[
                NAME,
                Param::required(
                    ROLE_PARAM,
                    Type::Str,
                    "A role in the app's `meta.uses.connections` or `meta.uses.mcp`, or a messaging name such as `@triage` in its `meta.uses.sessions.message`.",
                ),
                Param::required(
                    CONNECTION_PARAM,
                    Type::Str,
                    "The id or label of a connection of the role's service; for an MCP role, the server's name; for a messaging name, the id or title of the session that holds it now.",
                ),
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Binds a role of the installed app to another connection of its service, granting the write methods the active revision declares, binds an MCP role to a server as it is now, granting the tools the revision declares, or binds a messaging name to the session that holds it now, so the app's messages go to that session. Asks as a publish does. Returns `{name, role, connection, label, methods}`.",
        },
        MemberDoc {
            name: LOGS,
            params: &[
                NAME,
                Param::optional(
                    LIMIT_PARAM,
                    Type::Int,
                    Fallback::Int(DEFAULT_LOGS),
                    "Runs to return, at most 500.",
                ),
                Param::optional(
                    BEFORE_PARAM,
                    Type::Str,
                    Fallback::Null,
                    "A run id: lists the runs before it, for the next page.",
                ),
            ],
            returns: Type::List(&Type::Dict),
            replay_safe: true,
            read_first: false,
            page: "The app's runs, newest first, as `{run, tool, revision, principal, principal_id, occurrence, status, outcome, effects, started_at, finished_at}`. A trigger's run has principal `trigger`, its name as `principal_id`, and its occurrence key. A run still `started` is either still running or stopped before it finished. Its state writes did not apply, but HTTP requests it sent may already have changed something upstream. Check upstream before calling the tool again.",
        },
        MemberDoc {
            name: CALL,
            params: &[
                NAME,
                Param::required(TOOL_PARAM, Type::Str, "The tool's name."),
                INPUT,
            ],
            returns: Type::Any,
            replay_safe: false,
            read_first: false,
            page: "Calls a tool by name, as `<app>.<tool>(input)` does. It also reaches a shadowed app.",
        },
        MemberDoc {
            name: OPEN,
            params: &[NAME],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Opens the app's UI in a tab of each web page that shows this session. Returns `{opened, url}`: how many pages it asked, and the address of the app's page on the running `caudra serve`, absent while none runs. Refused for an app without `ui/index.tsx`.",
        },
    ],
};

/// What shadows an app's name in a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shadow {
    Builtin,
    Mcp,
}

impl Shadow {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => BUILTIN,
            Self::Mcp => MCP,
        }
    }
}

struct AppView {
    installed: Installed,
    shadow: Option<Shadow>,
}

impl AppView {
    fn name(&self) -> &str {
        &self.installed.meta.name
    }
}

/// The installed apps as one run sees them when it starts.
pub struct AppsModule {
    /// The state directory the service opened, which every later read of this run names.
    state_dir: Option<StateDir>,
    service: Result<Arc<Apps>, String>,
    connections: Option<Arc<dyn Connections>>,
    mcp: Option<Arc<McpPool>>,
    views: Vec<AppView>,
    taken: BTreeSet<String>,
}

/// The `apps` module of a run in `space` whose other modules already define `taken`.
/// Opening the service reads the disk, so it runs off the executor.
pub async fn module(taken: Vec<String>, space: SpaceContext) -> Arc<dyn HostModule> {
    let taken: BTreeSet<String> = taken.into_iter().collect();
    Arc::new(smol::unblock(move || AppsModule::open(taken, &space)).await)
}

impl AppsModule {
    fn open(taken: BTreeSet<String>, space: &SpaceContext) -> Self {
        let state_dir = StateDir::resolve().ok();
        let connections = state_dir.as_ref().map(connections);
        let mcp = state_dir.as_ref().map(mcp::pool);
        let service = state_dir
            .as_ref()
            .ok_or_else(|| NO_STATE.to_owned())
            .and_then(|state| shared(state).map_err(|error| error.to_string()));
        let installed = service
            .as_ref()
            .map_err(Clone::clone)
            .and_then(|apps| seen(apps, space));
        match installed {
            Ok(installed) => Self::over(state_dir, service, connections, mcp, installed, taken),
            Err(reason) => Self::over(state_dir, Err(reason), connections, mcp, Vec::new(), taken),
        }
    }

    fn over(
        state_dir: Option<StateDir>,
        service: Result<Arc<Apps>, String>,
        connections: Option<Arc<dyn Connections>>,
        mcp: Option<Arc<McpPool>>,
        installed: Vec<Installed>,
        taken: BTreeSet<String>,
    ) -> Self {
        let mut views: Vec<AppView> = installed
            .into_iter()
            .map(|installed| AppView {
                shadow: shadow(&installed.meta.name, &taken),
                installed,
            })
            .collect();
        views.sort_by(|a, b| a.name().cmp(b.name()));
        Self {
            state_dir,
            service,
            connections,
            mcp,
            views,
            taken,
        }
    }

    fn view(&self, name: &str) -> Option<&AppView> {
        self.views.iter().find(|view| view.name() == name)
    }

    /// The apps the snippet reaches by their own name.
    fn reachable(&self) -> impl Iterator<Item = &AppView> {
        self.views.iter().filter(|view| view.shadow.is_none())
    }

    /// The user's connections as far as `space` allows them.
    fn connections_in(&self, space: &SpaceContext) -> Option<SpaceConnections> {
        let saved = self.connections.clone()?;
        Some(SpaceConnections::new(saved, space.clone()))
    }

    fn service(&self) -> Result<Arc<Apps>, ScriptError> {
        self.service.clone().map_err(|reason| {
            ScriptError::new(ScriptErrorKind::Runtime, reason).with_code(ErrorCode::Unavailable)
        })
    }

    fn list(&self) -> Value {
        self.views
            .iter()
            .map(|view| {
                let Installed { revision, meta } = &view.installed;
                json!({
                    "name": meta.name,
                    "description": meta.description,
                    "revision": revision.digest,
                    "published_at": revision.published_at,
                    "tools": meta.tools.iter().map(|tool| json!({
                        "name": tool.name,
                        "description": tool.description,
                        "read_only": tool.read_only,
                        "destructive": tool.destructive,
                    })).collect::<Vec<_>>(),
                    "uses": meta.uses,
                    "shadowed_by": view.shadow.map(Shadow::as_str),
                })
            })
            .collect()
    }

    /// `list()`, each app with its health and the reasons behind it, read when the call runs.
    fn listing(&self) -> HostCallPlan {
        let mut listed = self.list();
        let apps = self.service.clone().ok();
        let state_dir = self.state_dir.clone();
        let installed: Vec<Installed> = self
            .views
            .iter()
            .map(|view| view.installed.clone())
            .collect();
        let names: Vec<String> = self
            .views
            .iter()
            .map(|view| view.name().to_owned())
            .collect();
        let run: CallRun = Box::new(move |_| {
            Box::pin(async move {
                let assessed = smol::unblock(move || {
                    let (apps, state) = apps.zip(state_dir)?;
                    let dependencies = Dependencies::read(&state);
                    assessments(&apps, &installed, &dependencies, now_millis())
                        .inspect_err(
                            |error| warn!(%error, "apps.list did not read the apps' health"),
                        )
                        .ok()
                })
                .await
                .unwrap_or_default();
                for (app, name) in listed.as_array_mut().into_iter().flatten().zip(&names) {
                    if let Some(assessment) = assessed.get(name) {
                        app[HEALTH_FIELD] = json!(assessment.health);
                        app[REASONS_FIELD] = json!(assessment.reasons);
                    }
                }
                Ok(answer(listed, &[]))
            })
        });
        local_plan(LIST, Map::new(), true, run)
    }

    fn app_help(&self, name: &str, tool: Option<&str>) -> Option<String> {
        let view = self.reachable().find(|view| view.name() == name)?;
        let lines: Vec<String> = view
            .installed
            .meta
            .tools
            .iter()
            .filter(|spec| tool.is_none_or(|tool| spec.name == tool))
            .map(|spec| {
                let tool = tool_view(spec);
                format!(
                    "await {name}.{}\n    {}",
                    signature(&spec.name, &tool).text,
                    spec.description.trim()
                )
            })
            .collect();
        Some(match (tool, lines.is_empty()) {
            (Some(tool), true) => no_tool(name, tool, &view.installed.meta),
            _ => format!(
                "App `{name}` ({}), revision {}:\n{}",
                view.installed.meta.description,
                short(&view.installed.revision.digest),
                lines.join("\n")
            ),
        })
    }

    /// A call to `tool` of the installed app `name`, asked about as `app:<name>.<tool>`.
    fn call_plan(
        &self,
        ctx: &ToolContext,
        name: &str,
        tool: &str,
        input: Value,
        called_as: String,
    ) -> Result<HostCallPlan, ScriptError> {
        let apps = self.service()?;
        let view = self.view(name).ok_or_else(|| no_app(name))?;
        check_access(&ctx.space, name, Access::Use)?;
        let spec = view
            .installed
            .meta
            .tool(tool)
            .ok_or_else(|| {
                ScriptError::new(
                    ScriptErrorKind::Attribute,
                    no_tool(name, tool, &view.installed.meta),
                )
                .with_code(ErrorCode::NotFound)
            })?
            .clone();
        let permission = Permission::ask(
            ToolKey::native(CODE_TOOL_NAME),
            tool_intent(name, &spec),
            Some(code_identity()),
        )
        .with_context(format!(
            "Calls the tool `{tool}` of the app `{name}` at revision {}",
            short(&view.installed.revision.digest)
        ));
        let row = CodeCall {
            server: name.to_owned(),
            tool: tool.to_owned(),
            called_as,
            input: input.clone(),
            ..CodeCall::default()
        };
        let (name, tool) = (name.to_owned(), tool.to_owned());
        let revision = view.installed.revision.digest.clone();
        let connections = self.connections.clone();
        let state_dir = self.state_dir.clone();
        let run: CallRun = Box::new(move |child: ToolContext| {
            Box::pin(async move {
                let invocation = smol::unblock(move || {
                    check_installed(&apps, &child.space, &name, Access::Use)?;
                    let space = child
                        .space
                        .through(ItemKind::App, &name)
                        .map_err(ToolError::from)?;
                    let session = session_of(&child);
                    let caller = Caller {
                        principal: Principal::Session,
                        id: session.as_deref(),
                    };
                    let secrets = app_secrets(&child, &name).map_err(ToolError::from)?;
                    let host = host(&child, space, secrets, connections, state_dir);
                    apps.invoke(&name, &tool, input, &revision, caller, &host)
                        .map_err(failure)
                })
                .await?;
                Ok(answer(invocation.result, &invocation.logs))
            })
        });
        Ok(HostCallPlan {
            row,
            permission,
            read_only: spec.read_only,
            run,
        })
    }

    fn checkout(&self, ctx: &ToolContext, call: &ScriptCall) -> Result<HostCallPlan, ScriptError> {
        let helper = qualified(CHECKOUT);
        let arguments = bind(&helper, CHECKOUT_PARAMS, call)?;
        let name = required_text(&arguments, &helper, NAME_PARAM)?;
        let prefix = text(&arguments, &helper, REVISION_PARAM)?;
        let apps = self.service()?;
        let scratch = scratch::local_dir(ctx.space.shown().space())
            .ok_or_else(|| ScriptError::new(ScriptErrorKind::Runtime, NO_SCRATCH))?;
        let run: CallRun = Box::new(move |child: ToolContext| {
            Box::pin(async move {
                child
                    .check_unasked(
                        &scratch.to_string_lossy(),
                        PermissionResourceKind::File,
                        PermissionResourceAccess::Write,
                    )
                    .await?;
                let session = session_of(&child);
                let value = smol::unblock(move || {
                    let root = checkouts_root(&scratch)?;
                    if name.contains(BUNDLED_SEPARATOR) {
                        if prefix.is_some() {
                            return Err(format!("{name} {BUNDLED_REVISION}").into());
                        }
                        return check_out_bundled(&apps, &child.space, &name, &root);
                    }
                    check_installed(&apps, &child.space, &name, Access::Read)?;
                    let revision = resolve_revision(&apps, &name, prefix.as_deref())?;
                    let dir = free_dir(&root, &format!("{name}-{}", short(&revision.digest)))?;
                    let digest = apps
                        .store()
                        .checkout(&name, Some(&revision.digest), &dir)
                        .map_err(|error| error.to_string())?;
                    record_use(&apps, &name, session.as_deref(), SourceUse::Checkout);
                    Ok::<_, ToolError>(json!({ "dir": dir, "revision": digest }))
                })
                .await?;
                Ok(answer(value, &[]))
            })
        });
        Ok(local_plan(CHECKOUT, arguments, true, run))
    }

    fn validate(&self, ctx: &ToolContext, call: &ScriptCall) -> Result<HostCallPlan, ScriptError> {
        let (arguments, dir) = draft_arguments(ctx, VALIDATE, DIR_PARAMS, call)?;
        let run: CallRun = Box::new(move |child: ToolContext| {
            Box::pin(async move {
                check_draft(&child, &dir).await?;
                let report = smol::unblock(move || validate_dir(&dir))
                    .await
                    .map_err(|error| other(error.to_string()))?;
                let value = json!({
                    "ok": report.is_ok(),
                    "meta": report.meta,
                    "diagnostics": report.diagnostics,
                });
                Ok(answer(value, &[]))
            })
        });
        Ok(local_plan(VALIDATE, arguments, true, run))
    }

    fn test(&self, ctx: &ToolContext, call: &ScriptCall) -> Result<HostCallPlan, ScriptError> {
        let (arguments, dir) = draft_arguments(ctx, TEST, DIR_PARAMS, call)?;
        let run: CallRun = Box::new(move |child: ToolContext| {
            Box::pin(async move {
                check_draft(&child, &dir).await?;
                let results = smol::unblock(move || {
                    let bundle = Bundle::read(&dir).map_err(|error| error.to_string())?;
                    run_tests(&bundle).map_err(|error| error.to_string())
                })
                .await
                .map_err(other)?;
                let passed = results.iter().filter(|result| result.passed()).count();
                let value = json!({
                    "passed": passed,
                    "failed": results.len() - passed,
                    "results": results,
                });
                Ok(answer(value, &[]))
            })
        });
        Ok(local_plan(TEST, arguments, true, run))
    }

    fn try_draft(&self, ctx: &ToolContext, call: &ScriptCall) -> Prepared {
        let planned = (|| {
            let (arguments, dir) = draft_arguments(ctx, TRY, TRY_PARAMS, call)?;
            let helper = qualified(TRY);
            let tool = required_text(&arguments, &helper, TOOL_PARAM)?;
            let input = object_input(&arguments, &helper)?;
            Ok::<_, ScriptError>((arguments, dir, tool, input, self.service()?))
        })();
        let (arguments, dir, tool, input, apps) = match planned {
            Ok(planned) => planned,
            Err(error) => return Prepared::Plan(Err(error)),
        };
        let taken = self.taken.clone();
        let state_dir = self.state_dir.clone();
        let ctx = ctx.clone();
        Prepared::Later(Box::pin(async move {
            check_draft(&ctx, &dir).await?;
            let (bundle, meta, state, apps) = smol::unblock(move || {
                let (bundle, meta) = draft(&dir)?;
                let space = ctx.space.current().map_err(|refusal| refusal.to_string())?;
                let installed = shadow(&meta.name, &taken).is_none()
                    && space.sees(ItemKind::App, &meta.name)
                    && apps
                        .active(&meta.name)
                        .map_err(|error| error.to_string())?
                        .is_some();
                let state = match installed {
                    true => TrialState::Installed,
                    false => TrialState::Empty,
                };
                Ok::<_, String>((bundle, meta, state, apps))
            })
            .await
            .map_err(runtime)?;
            let reads = match state {
                TrialState::Installed => format!(
                    "It reads the state of the installed app `{}` and changes none of it.",
                    meta.name
                ),
                TrialState::Empty => "It starts from an empty state.".to_owned(),
            };
            let permission = code_permission(
                format!("{APPS_MODULE}.{TRY}:{}.{tool}", meta.name),
                &meta.name,
                PermissionResourceAccess::Read,
                PermissionRisk::Low,
                format!(
                    "Runs the draft tool `{tool}` of the app `{}` for real, without secrets. {reads}\n{}",
                    meta.name,
                    capabilities(&meta)
                ),
            );
            let run: CallRun = Box::new(move |child: ToolContext| {
                Box::pin(async move {
                    if state == TrialState::Installed {
                        check_access(&child.space, &meta.name, Access::Read)?;
                    }
                    let secrets = SecretSources {
                        session: child.secrets.clone(),
                        shell_env: child.shell_env(),
                    };
                    let host = host(&child, child.space.clone(), secrets, None, state_dir);
                    let trial =
                        smol::unblock(move || apps.try_draft(&bundle, &tool, input, state, &host))
                            .await
                            .map_err(failure)?;
                    match trial.result {
                        Ok(result) => {
                            let value = json!({
                                "result": result,
                                "effects": trial.effects,
                                "logs": trial.logs,
                            });
                            Ok(answer(value, &[]))
                        }
                        Err(error) => Err(other(with_logs(error.to_string(), &trial.logs))),
                    }
                })
            });
            Ok(Box::new(HostCallPlan {
                row: row(TRY, arguments),
                permission,
                read_only: true,
                run,
            }))
        }))
    }

    fn publish(&self, ctx: &ToolContext, call: &ScriptCall) -> Prepared {
        let planned = (|| {
            let (arguments, dir) = draft_arguments(ctx, PUBLISH, PUBLISH_PARAMS, call)?;
            let helper = qualified(PUBLISH);
            let expected = match arguments.get(EXPECTED_PARAM) {
                None => Expected::Active,
                Some(Value::Null) => Expected::Revision(None),
                Some(_) => Expected::Revision(text(&arguments, &helper, EXPECTED_PARAM)?),
            };
            let chosen = chosen_by_role(&arguments, &helper, CONNECTIONS_PARAM)?;
            let chosen_mcp = chosen_by_role(&arguments, &helper, MCP_PARAM)?;
            Ok::<_, ScriptError>((
                arguments,
                dir,
                expected,
                chosen,
                chosen_mcp,
                self.service()?,
            ))
        })();
        let (arguments, dir, expected, chosen, chosen_mcp, apps) = match planned {
            Ok(planned) => planned,
            Err(error) => return Prepared::Plan(Err(error)),
        };
        let taken = self.taken.clone();
        let connections = self.connections_in(&ctx.space);
        let mcp = self.mcp.clone();
        let ctx = ctx.clone();
        Prepared::Later(Box::pin(async move {
            check_draft(&ctx, &dir).await?;
            let holders = holders(peers::session(&ctx).ok()).await;
            let staged = smol::unblock(move || {
                let bindable = Bindable {
                    space: &ctx.space,
                    connections: connections.as_ref(),
                    holders: holders.as_deref().map_err(String::as_str),
                    chosen: &chosen,
                    mcp: mcp.as_deref(),
                    chosen_mcp: &chosen_mcp,
                    cancel: &ctx.cancel,
                };
                stage(apps, &bindable, &dir, &taken, expected)
            })
            .await?;
            let Staged {
                apps,
                bundle,
                name,
                previous,
                change:
                    Change {
                        context,
                        widens,
                        bindings: bound,
                        read,
                    },
            } = staged;
            let permission = code_permission(
                format!("{APPS_MODULE}.{PUBLISH}:{name}"),
                &name,
                PermissionResourceAccess::Write,
                change_risk(widens),
                context,
            );
            let run: CallRun = Box::new(move |child: ToolContext| {
                Box::pin(async move {
                    let used = name.clone();
                    let (published, bound) = smol::unblock(move || {
                        let space = check_publish(&apps, &child.space, &used)?;
                        let published = apps
                            .publish_over(space, &bundle, previous.as_deref(), &bound, &read)
                            .map_err(failure)?;
                        let session = session_of(&child);
                        record_use(&apps, &used, session.as_deref(), SourceUse::Publish);
                        Ok::<_, CallFailure>((published, bound))
                    })
                    .await?;
                    let value = json!({
                        "name": name,
                        "revision": published.digest,
                        "previous": published.previous,
                        "connections": bound_value(&bound),
                    });
                    Ok(answer(value, &[]))
                })
            });
            Ok(Box::new(HostCallPlan {
                row: row(PUBLISH, arguments),
                permission,
                read_only: false,
                run,
            }))
        }))
    }

    fn rollback(&self, ctx: &ToolContext, call: &ScriptCall) -> Prepared {
        let connections = self.connections_in(&ctx.space);
        let mcp = self.mcp.clone();
        let helper = qualified(ROLLBACK);
        let planned = (|| {
            let arguments = bind(&helper, ROLLBACK_PARAMS, call)?;
            let name = required_text(&arguments, &helper, NAME_PARAM)?;
            let prefix = required_text(&arguments, &helper, REVISION_PARAM)?;
            Ok::<_, ScriptError>((arguments, name, prefix, self.service()?))
        })();
        let (arguments, name, prefix, apps) = match planned {
            Ok(planned) => planned,
            Err(error) => return Prepared::Plan(Err(error)),
        };
        let (space, cancel) = (ctx.space.clone(), ctx.cancel.clone());
        Prepared::Later(Box::pin(async move {
            let (name, plan, apps) = smol::unblock(move || {
                check_installed(&apps, &space, &name, Access::Home)?;
                let plan = plan_rollback(
                    &apps,
                    &space,
                    connections.as_ref(),
                    mcp.as_deref(),
                    &cancel,
                    &name,
                    &prefix,
                )?;
                Ok::<_, ToolError>((name, plan, apps))
            })
            .await?;
            let RollbackPlan {
                target,
                active,
                context,
                widens,
                bindings: bound,
                read,
            } = plan;
            let permission = code_permission(
                rollback_scope(&name),
                &name,
                PermissionResourceAccess::Write,
                change_risk(widens),
                context,
            );
            let digest = target.digest;
            let run: CallRun = Box::new(move |child: ToolContext| {
                Box::pin(async move {
                    let (name, published) = smol::unblock(move || {
                        check_installed(&apps, &child.space, &name, Access::Home)?;
                        apps.rollback(&name, &digest, &active, &bound, &read)
                            .map(|published| (name, published))
                            .map_err(failure)
                    })
                    .await?;
                    let value = json!({
                        "name": name,
                        "revision": published.digest,
                        "previous": published.previous,
                    });
                    Ok(answer(value, &[]))
                })
            });
            Ok(Box::new(HostCallPlan {
                row: row(ROLLBACK, arguments),
                permission,
                read_only: false,
                run,
            }))
        }))
    }

    fn bind(&self, ctx: &ToolContext, call: &ScriptCall) -> Prepared {
        let helper = qualified(BIND);
        let planned = (|| {
            let arguments = bind(&helper, BIND_PARAMS, call)?;
            let name = required_text(&arguments, &helper, NAME_PARAM)?;
            let role = required_text(&arguments, &helper, ROLE_PARAM)?;
            let role = messaging_target(&role).unwrap_or(role);
            let given = required_text(&arguments, &helper, CONNECTION_PARAM)?;
            Ok::<_, ScriptError>((arguments, name, role, given, self.service()?))
        })();
        let (arguments, name, role, given, apps) = match planned {
            Ok(planned) => planned,
            Err(error) => return Prepared::Plan(Err(error)),
        };
        let connections = self.connections_in(&ctx.space);
        let mcp = self.mcp.clone();
        let (space, cancel) = (ctx.space.clone(), ctx.cancel.clone());
        let peer = is_messaging_name(&role)
            .then(|| peers::session(ctx).ok())
            .flatten();
        Prepared::Later(Box::pin(async move {
            let holders = holders(peer).await.map_err(runtime)?;
            let (apps, name, binding) = smol::unblock(move || {
                check_installed(&apps, &space, &name, Access::Home)?;
                let bindable = Bindable {
                    space: &space,
                    connections: connections.as_ref(),
                    holders: Ok(&holders),
                    chosen: &BTreeMap::new(),
                    mcp: mcp.as_deref(),
                    chosen_mcp: &BTreeMap::new(),
                    cancel: &cancel,
                };
                let binding = match is_messaging_name(&role) {
                    true => rebind_session(&apps, &holders, &name, &role, &given)?,
                    false => rebind(&apps, &bindable, &name, &role, &given)?,
                };
                Ok::<_, ToolError>((apps, name, binding))
            })
            .await?;
            let bound = match binding.service.as_str() {
                SESSION_SERVICE => format!("the {}", bindings::describe_session(&binding)),
                MCP_SERVICE => bindings::describe_mcp(&binding),
                _ => format!(
                    "the {} connection {} ({})",
                    binding.service,
                    binding.label,
                    bindings::grant(&binding.methods)
                ),
            };
            let permission = code_permission(
                format!("{APPS_MODULE}.{BIND}:{name}"),
                &name,
                PermissionResourceAccess::Write,
                PermissionRisk::Medium,
                format!(
                    "Binds the role `{}` of the app `{name}` at revision {} to {bound}",
                    binding.role,
                    short(&binding.revision),
                ),
            );
            let run: CallRun = Box::new(move |child: ToolContext| {
                Box::pin(async move {
                    let (name, binding) = smol::unblock(move || {
                        check_installed(&apps, &child.space, &name, Access::Home)?;
                        apps.bind(&name, &binding)
                            .map(|()| (name, binding))
                            .map_err(failure)
                    })
                    .await?;
                    let value = json!({
                        "name": name,
                        "role": binding.role,
                        "connection": binding.connection,
                        "label": binding.label,
                        "methods": binding.methods,
                    });
                    Ok(answer(value, &[]))
                })
            });
            Ok(Box::new(HostCallPlan {
                row: row(BIND, arguments),
                permission,
                read_only: false,
                run,
            }))
        }))
    }

    fn open_ui(&self, ctx: &ToolContext, call: &ScriptCall) -> Result<HostCallPlan, ScriptError> {
        let helper = qualified(OPEN);
        let arguments = bind(&helper, OPEN_PARAMS, call)?;
        let name = required_text(&arguments, &helper, NAME_PARAM)?;
        let apps = self.service()?;
        let state_dir = self.state_dir.clone();
        let session = ctx.session_id.as_ref().map(SessionRef::id);
        let run: CallRun = Box::new(move |child: ToolContext| {
            Box::pin(async move {
                let (has_ui, url) = smol::unblock({
                    let name = name.clone();
                    move || {
                        check_installed(&apps, &child.space, &name, Access::Use)?;
                        let has_ui = apps
                            .active(&name)
                            .and_then(|installed| {
                                installed.map_or(Ok(None), |installed| {
                                    apps.has_ui(&installed.revision).map(Some)
                                })
                            })
                            .map_err(failure)?;
                        let url = state_dir.and_then(|state| page_url(&state, &name));
                        Ok::<_, CallFailure>((has_ui, url))
                    }
                })
                .await?;
                match has_ui {
                    None => return Err(not_installed(&name).into()),
                    Some(false) => return Err(other(format!("{name} {NO_UI}"))),
                    Some(true) => {}
                }
                let opened =
                    session.map_or(0, |session| app_tabs::open(session, Opening::App(&name)));
                let mut value = json!({ "opened": opened });
                if let Some(url) = url {
                    value[URL_FIELD] = Value::String(url);
                }
                Ok(answer(value, &[]))
            })
        });
        Ok(local_plan(OPEN, arguments, true, run))
    }

    fn logs(&self, call: &ScriptCall) -> Result<HostCallPlan, ScriptError> {
        let helper = qualified(LOGS);
        let arguments = bind(&helper, LOGS_PARAMS, call)?;
        let name = required_text(&arguments, &helper, NAME_PARAM)?;
        let limit = count(&arguments, &helper, LIMIT_PARAM)?.unwrap_or(DEFAULT_LOGS);
        let before = text(&arguments, &helper, BEFORE_PARAM)?
            .map(|run| run.parse::<AppRunId>())
            .transpose()
            .map_err(|error| ScriptError::new(ScriptErrorKind::Value, error.to_string()))?;
        let apps = self.service()?;
        let run: CallRun = Box::new(move |child: ToolContext| {
            Box::pin(async move {
                let runs = smol::unblock(move || {
                    check_installed(&apps, &child.space, &name, Access::Read)?;
                    apps.runs(&name, before, limit.min(MAX_RUNS_PAGE))
                        .map_err(failure)
                })
                .await?;
                Ok(answer(runs.iter().map(run_value).collect(), &[]))
            })
        });
        Ok(local_plan(LOGS, arguments, true, run))
    }
}

/// Which revision a publish may replace.
enum Expected {
    /// The one active when the call is made.
    Active,
    Revision(Option<String>),
}

/// A draft ready to publish: the bundle read once, which the prompt describes and the publish
/// writes, and the revision it replaces.
struct Staged {
    apps: Arc<Apps>,
    bundle: Bundle,
    name: String,
    previous: Option<String>,
    change: Change,
}

/// What a publish or rollback prompt says, and whether the revision reaches more than the
/// active one, which makes its prompt a medium risk.
struct Change {
    context: String,
    widens: bool,
    /// The roles' connections once the revision is active.
    bindings: Vec<AppBinding>,
    /// The roles' connections the change was planned from, which must hold when it commits.
    read: Vec<AppBinding>,
}

/// What a publish, rollback or bind may bind a revision's roles and messaging names to.
struct Bindable<'a> {
    /// Whose limits say which MCP servers a role may be bound to.
    space: &'a SpaceContext,
    connections: Option<&'a SpaceConnections>,
    /// The sessions that hold a messaging name now, or why they did not read, which matters only
    /// to a revision that messages sessions by name.
    holders: Result<&'a [Holder], &'a str>,
    /// The connection the call names for a role, by id or label.
    chosen: &'a BTreeMap<String, String>,
    mcp: Option<&'a McpPool>,
    /// The MCP server the call names for a role.
    chosen_mcp: &'a BTreeMap<String, String>,
    /// Stops waiting for an MCP server to start.
    cancel: &'a CancelToken,
}

/// Reads the draft once, refuses a name the session already uses or another space has, and finds
/// the revision it would replace, which must be the expected one.
fn stage(
    apps: Arc<Apps>,
    bindable: &Bindable,
    dir: &Path,
    taken: &BTreeSet<String>,
    expected: Expected,
) -> Result<Staged, ToolError> {
    let (bundle, meta) = draft(dir)?;
    if let Some(shadow) = shadow(&meta.name, taken) {
        return Err(format!(
            "the name `{}` belongs to {}: rename the app in its header",
            meta.name,
            match shadow {
                Shadow::Builtin => "a builtin module or a JavaScript global",
                Shadow::Mcp => "a connected MCP server",
            }
        )
        .into());
    }
    check_publish(&apps, bindable.space, &meta.name)?;
    let active = apps.active(&meta.name).map_err(|error| error.to_string())?;
    let found = active.as_ref().map(|active| active.revision.digest.clone());
    if let Expected::Revision(expected) = &expected
        && *expected != found
    {
        return Err(format!(
            "app `{}` is at revision {}, not {}: read apps.list() and publish again",
            meta.name,
            found.as_deref().unwrap_or("none"),
            expected.as_deref().unwrap_or("none")
        )
        .into());
    }
    let change = change(
        &apps,
        bindable,
        &bundle,
        &meta,
        active.as_ref(),
        DRAFT_SOURCE,
    )?;
    Ok(Staged {
        apps,
        bundle,
        name: meta.name,
        previous: found,
        change,
    })
}

/// What rolling an app back to a revision of its history changes, read once, so what a prompt
/// or a page shows is what runs.
pub struct RollbackPlan {
    pub target: Revision,
    /// The digest of the revision active when the plan was read.
    pub active: String,
    /// What a prompt shows: what the target may reach that the active revision could not, or
    /// no longer reach, its roles' connections, and the source diff.
    pub context: String,
    /// Whether the target reaches anything the active revision could not.
    pub widens: bool,
    pub bindings: Vec<AppBinding>,
    /// The roles' connections the plan was read with, which must hold when it commits.
    pub read: Vec<AppBinding>,
}

impl RollbackPlan {
    /// What a page's confirmation names back: it holds only while the app, both revisions, what
    /// the prompt showed and the bindings stay the same.
    pub fn approval(&self, name: &str) -> String {
        let approval = json!({
            "app": name,
            "active": self.active,
            "target": self.target.digest,
            "context": sha256_hex(&[self.context.as_bytes()]),
            "bindings": bound_value(&self.bindings),
        });
        sha256_hex(&[canonical_json(&approval).as_bytes()])
    }
}

/// What rolling the app `name` back to `revision`, its digest or a unique prefix of it, changes
/// against the revision active now, its roles bound as [`bindings::plan`] proposes among what
/// `space` allows. Whether the caller may roll the app back is checked before. Blocks.
pub fn plan_rollback(
    apps: &Apps,
    space: &SpaceContext,
    connections: Option<&SpaceConnections>,
    mcp: Option<&McpPool>,
    cancel: &CancelToken,
    name: &str,
    revision: &str,
) -> Result<RollbackPlan, String> {
    let target = resolve_revision(apps, name, Some(revision))?;
    let active = apps
        .active(name)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("app `{name}` has no active revision"))?;
    let bundle = apps
        .store()
        .bundle(&target)
        .map_err(|error| error.to_string())?;
    let meta = apps.meta(&target).map_err(|error| error.to_string())?;
    let bindable = Bindable {
        space,
        connections,
        holders: Ok(&[]),
        chosen: &BTreeMap::new(),
        mcp,
        chosen_mcp: &BTreeMap::new(),
        cancel,
    };
    let change = change(
        apps,
        &bindable,
        &bundle,
        &meta,
        Some(&active),
        TARGET_SOURCE,
    )?;
    Ok(RollbackPlan {
        target,
        active: active.revision.digest,
        context: change.context,
        widens: change.widens,
        bindings: change.bindings,
        read: change.read,
    })
}

/// The scope a rollback of the app `name` asks under, as a rule names it.
fn rollback_scope(name: &str) -> String {
    format!("{APPS_MODULE}.{ROLLBACK}:{name}")
}

/// What making `bundle` the active revision in place of `active` changes, its source shown as
/// `label` in the diff against the active one, its roles bound as `bindable` chooses or as
/// [`bindings::plan`] proposes, and its messaging names bound to the sessions that hold them, as
/// [`bindings::plan_sessions`] proposes.
fn change(
    apps: &Apps,
    bindable: &Bindable,
    bundle: &Bundle,
    meta: &AppMeta,
    active: Option<&Installed>,
    label: &str,
) -> Result<Change, String> {
    let digest = bundle.digest();
    let roles = &meta.uses.connections;
    let available = match bindable.connections {
        Some(connections) if !roles.is_empty() => connections.available()?,
        _ => Vec::new(),
    };
    let current = apps
        .bindings(&meta.name)
        .map_err(|error| error.to_string())?;
    let Plan {
        mut bindings,
        mut lines,
        widens: binds_connections,
    } = bindings::plan(roles, &current, &available, bindable.chosen, &digest)
        .map_err(|error| error.to_string())?;
    let targets = session_targets(meta);
    let holders = match targets.is_empty() {
        true => &[],
        false => bindable.holders.map_err(str::to_owned)?,
    };
    let sessions = bindings::plan_sessions(&targets, &current, holders, &digest)
        .map_err(|error| error.to_string())?;
    bindings.extend(sessions.bindings);
    lines.extend(sessions.lines);
    let roles = &meta.uses.mcp;
    let named_then = mcp_headers_then(apps, &meta.name, &current);
    let servers = mcp_servers(bindable, roles, &current, &named_then)?;
    let servers = bindings::plan_mcp(
        roles,
        &current,
        &servers,
        &named_then,
        bindable.chosen_mcp,
        &digest,
    )
    .map_err(|error| error.to_string())?;
    bindings.extend(servers.bindings);
    lines.extend(servers.lines);
    let binds_more = binds_connections || sessions.widens || servers.widens;
    let Some(active) = active else {
        return Ok(Change {
            context: publish_context(meta, &digest, None, &lines),
            widens: true,
            bindings,
            read: current,
        });
    };
    let before = apps
        .store()
        .bundle(&active.revision)
        .map_err(|error| error.to_string())?;
    let diff = source_diff(
        before.source().map_err(|error| error.to_string())?,
        bundle.source().map_err(|error| error.to_string())?,
        label,
    );
    Ok(Change {
        context: format!(
            "{}\n{diff}",
            publish_context(
                meta,
                &digest,
                Some((&active.revision.digest, &active.meta)),
                &lines
            )
        ),
        widens: binds_more || widens(&active.meta, meta),
        bindings,
        read: current,
    })
}

/// The server each MCP role of `current` named in the header of the revision its binding was
/// made for, by role. A revision that does not read names none.
fn mcp_headers_then(
    apps: &Apps,
    name: &str,
    current: &[AppBinding],
) -> BTreeMap<String, Option<String>> {
    current
        .iter()
        .filter(|binding| binding.service == MCP_SERVICE)
        .filter_map(|binding| {
            let revision = apps
                .store()
                .revision(name, Some(&binding.revision))
                .inspect_err(|error| warn!(app = name, revision = %binding.revision, %error, "could not read the revision an MCP binding was made for"))
                .ok()?;
            let meta = apps.meta(&revision).ok()?;
            let named = meta.uses.mcp_role(&binding.role)?.server.clone();
            Some((binding.role.clone(), named))
        })
        .collect()
}

/// The servers `roles` would be bound to, as [`bindings::plan_mcp`] picks them with
/// `named_then`, read from the pool, which starts one it has no listing of. Every server lists
/// its tools within one [`DISCOVERY_TIMEOUT`]. One the user lacks is left out, which the plan
/// refuses.
fn mcp_servers(
    bindable: &Bindable,
    roles: &[McpRole],
    current: &[AppBinding],
    named_then: &BTreeMap<String, Option<String>>,
) -> Result<Vec<McpServer>, String> {
    let Some(pool) = bindable.mcp.filter(|_| !roles.is_empty()) else {
        return Ok(Vec::new());
    };
    let names: BTreeSet<String> = roles
        .iter()
        .map(|role| {
            let before = current
                .iter()
                .find(|binding| binding.role == role.name && binding.service == MCP_SERVICE);
            bindings::mcp_server_for(
                role,
                before,
                named_then.get(&role.name).and_then(Option::as_deref),
                bindable.chosen_mcp.get(&role.name),
            )
        })
        .collect();
    let deadline = Instant::now() + DISCOVERY_TIMEOUT;
    let mut servers = Vec::with_capacity(names.len());
    for name in names {
        if let Some(server) = pool
            .server(bindable.space, &name, deadline, bindable.cancel)
            .map_err(|failed| failed.failure.message)?
        {
            servers.push(server);
        }
    }
    Ok(servers)
}

/// The sessions that hold a messaging name now, which a publish or bind may bind the name to.
/// None when this call cannot reach agent messaging.
async fn holders(peer: Option<PeerSession>) -> Result<Vec<Holder>, String> {
    let Some(peer) = peer else {
        return Ok(Vec::new());
    };
    Ok(peer
        .name_holders()
        .await?
        .into_iter()
        .map(|(name, session, title)| Holder {
            name: handle_address(&name),
            session: session.to_string(),
            title,
        })
        .collect())
}

/// Whether `next` may reach what `before` could not: an origin, a secret, a tool or a trigger it
/// did not have, a tool that writes or destroys where it did not, a trigger that fires
/// differently, sessions it could not open or message, a handler for the end of a
/// commissioned session's first turn, notifications to the user's devices, the user's decision
/// engine or embedding endpoint, or the models of the user's accounts.
fn widens(before: &AppMeta, next: &AppMeta) -> bool {
    let gains = |old: &[String], new: &[String]| new.iter().any(|item| !old.contains(item));
    gains(&before.uses.http, &next.uses.http)
        || gains(&before.uses.secrets, &next.uses.secrets)
        || gains(&session_roots(before), &session_roots(next))
        || gains(&session_targets(before), &session_targets(next))
        || next.tools.iter().any(|tool| {
            before
                .tool(&tool.name)
                .is_none_or(|old| tool_widens(old, tool))
        })
        || next
            .triggers
            .iter()
            .any(|trigger| before.trigger(&trigger.name) != Some(trigger))
        || (next.commission_finished && !before.commission_finished)
        || (next.uses.notify && !before.uses.notify)
        || (next.uses.decisions && !before.uses.decisions)
        || (next.uses.models && !before.uses.models)
        || (next.uses.embeddings && !before.uses.embeddings)
}

/// The directories `meta`'s trigger handlers may open sessions under.
fn session_roots(meta: &AppMeta) -> Vec<String> {
    meta.uses
        .sessions
        .as_ref()
        .map(|sessions| sessions.cwd.clone())
        .unwrap_or_default()
}

/// The sessions `meta`'s trigger handlers may message.
fn session_targets(meta: &AppMeta) -> Vec<String> {
    meta.uses
        .sessions
        .as_ref()
        .map(|sessions| sessions.message.clone())
        .unwrap_or_default()
}

fn tool_widens(before: &ToolSpec, next: &ToolSpec) -> bool {
    (before.read_only && !next.read_only) || (!before.destructive && next.destructive)
}

/// What a publish or rollback prompt says under the call: the app, the revision it replaces
/// and the new one, what the new one may reach that the old could not, or no longer reach, and
/// the `connections` lines of its roles.
fn publish_context(
    next: &AppMeta,
    digest: &str,
    previous: Option<(&str, &AppMeta)>,
    connections: &[String],
) -> String {
    let Some((previous_digest, previous)) = previous else {
        let mut lines = vec![format!(
            "Publishes the new app `{}` at revision {}",
            next.name,
            short(digest)
        )];
        reach(&mut lines, None, next);
        lines.extend_from_slice(connections);
        return lines.join("\n");
    };
    let mut lines = vec![format!(
        "Publishes the app `{}`: revision {} -> {}",
        next.name,
        short(previous_digest),
        short(digest)
    )];
    reach(&mut lines, Some(previous), next);
    lines.extend_from_slice(connections);
    if !lines[1..].iter().any(|line| line.starts_with(CHANGE_MARKS)) {
        lines.push("No capability changes".to_owned());
    }
    lines.join("\n")
}

/// Everything `meta` may reach, for an app no earlier revision limits.
fn capabilities(meta: &AppMeta) -> String {
    let mut lines = Vec::new();
    reach(&mut lines, None, meta);
    lines.join("\n")
}

/// The origins, secrets and tools `next` gains over `before` and drops, each new tool with
/// what it may do, and each kept tool that may now do more.
fn reach(lines: &mut Vec<String>, before: Option<&AppMeta>, next: &AppMeta) {
    let set = |items: Option<&Vec<String>>| {
        items
            .into_iter()
            .flatten()
            .cloned()
            .collect::<BTreeSet<_>>()
    };
    diff(
        lines,
        "http",
        &set(before.map(|meta| &meta.uses.http)),
        &set(Some(&next.uses.http)),
    );
    diff(
        lines,
        "secret",
        &set(before.map(|meta| &meta.uses.secrets)),
        &set(Some(&next.uses.secrets)),
    );
    diff(
        lines,
        SESSION_ROOT,
        &set(before.map(session_roots).as_ref()),
        &set(Some(&session_roots(next))),
    );
    diff(
        lines,
        SESSION_TARGET,
        &set(before.map(session_targets).as_ref()),
        &set(Some(&session_targets(next))),
    );
    for trigger in &next.triggers {
        match before.and_then(|meta| meta.trigger(&trigger.name)) {
            None => lines.push(format!("+ trigger {} ({})", trigger.name, firing(trigger))),
            Some(old) if old != trigger => lines.push(format!(
                "~ trigger {} was {}, now {}",
                trigger.name,
                firing(old),
                firing(trigger)
            )),
            Some(_) => {}
        }
    }
    let finished_before = before.is_some_and(|meta| meta.commission_finished);
    match (finished_before, next.commission_finished) {
        (false, true) => lines.push(format!("+ {FINISHED_HANDLER}")),
        (true, false) => lines.push(format!("- {FINISHED_HANDLER}")),
        _ => {}
    }
    match (
        before.is_some_and(|meta| meta.uses.notify),
        next.uses.notify,
    ) {
        (false, true) => lines.push(format!("+ {NOTIFY}")),
        (true, false) => lines.push(format!("- {NOTIFY}")),
        _ => {}
    }
    match (
        before.is_some_and(|meta| meta.uses.decisions),
        next.uses.decisions,
    ) {
        (false, true) => lines.push(format!("+ {DECISIONS} {}", decisions_target())),
        (true, false) => lines.push(format!("- {DECISIONS}")),
        _ => {}
    }
    match (
        before.is_some_and(|meta| meta.uses.models),
        next.uses.models,
    ) {
        (false, true) => lines.push(format!("+ {MODELS}")),
        (true, false) => lines.push(format!("- {MODELS}")),
        _ => {}
    }
    match (
        before.is_some_and(|meta| meta.uses.embeddings),
        next.uses.embeddings,
    ) {
        (false, true) => lines.push(format!("+ {EMBEDDINGS} {}", embeddings_target())),
        (true, false) => lines.push(format!("- {EMBEDDINGS}")),
        _ => {}
    }
    for tool in &next.tools {
        match before.and_then(|meta| meta.tool(&tool.name)) {
            None => lines.push(format!("+ tool {} ({})", tool.name, tool_flags(tool))),
            Some(old) if tool_widens(old, tool) => lines.push(format!(
                "~ tool {} was {}, now {}",
                tool.name,
                tool_flags(old),
                tool_flags(tool)
            )),
            Some(_) => {}
        }
    }
    let Some(before) = before else {
        return;
    };
    lines.extend(
        before
            .tools
            .iter()
            .filter(|tool| next.tool(&tool.name).is_none())
            .map(|tool| format!("- tool {}", tool.name)),
    );
    lines.extend(
        before
            .triggers
            .iter()
            .filter(|trigger| next.trigger(&trigger.name).is_none())
            .map(|trigger| format!("- trigger {}", trigger.name)),
    );
}

/// When a trigger fires, as a prompt shows it.
fn firing(trigger: &TriggerSpec) -> String {
    match &trigger.kind {
        TriggerKind::Schedule { cron, timezone } => format!(
            "schedule `{cron}` in {}",
            timezone.as_deref().unwrap_or(SYSTEM_ZONE)
        ),
        TriggerKind::Webhook { secret, scheme } => {
            format!("webhook signed with {secret}, {} scheme", scheme.as_str())
        }
    }
}

fn tool_flags(tool: &ToolSpec) -> &'static str {
    match (tool.read_only, tool.destructive) {
        (true, _) => "read-only",
        (false, false) => "writes",
        (false, true) => "writes, destructive",
    }
}

fn diff(lines: &mut Vec<String>, kind: &str, before: &BTreeSet<String>, after: &BTreeSet<String>) {
    lines.extend(
        after
            .difference(before)
            .map(|item| format!("+ {kind} {item}")),
    );
    lines.extend(
        before
            .difference(after)
            .map(|item| format!("- {kind} {item}")),
    );
}

/// A unified diff of the active `app.ts` against the new one, cut to what a prompt can show.
fn source_diff(before: &str, after: &str, label: &str) -> String {
    let text = TextDiff::from_lines(before, after)
        .unified_diff()
        .context_radius(DIFF_CONTEXT)
        .header(ACTIVE_SOURCE, label)
        .to_string();
    if text.is_empty() {
        return "app.ts is unchanged".to_owned();
    }
    let total = text.lines().count();
    let mut shown = String::new();
    for (count, line) in text.lines().enumerate() {
        let line = &line[..line.floor_char_boundary(MAX_DIFF_LINE_BYTES)];
        if count == MAX_DIFF_LINES || shown.len() + line.len() > MAX_DIFF_BYTES {
            return format!("{shown}... {} more diff lines not shown", total - count);
        }
        shown.push_str(line);
        shown.push('\n');
    }
    shown
}

/// The binding of `role` of the active revision of `name` to the connection `given` names,
/// granting the writes the revision declares, or of an MCP role to the server `given` names as
/// it is now, granting the tools the revision declares.
fn rebind(
    apps: &Apps,
    bindable: &Bindable,
    name: &str,
    role: &str,
    given: &str,
) -> Result<AppBinding, String> {
    let active = apps
        .active(name)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("app `{name}` has no active revision"))?;
    if let Some(declared) = active.meta.uses.mcp_role(role) {
        let deadline = Instant::now() + DISCOVERY_TIMEOUT;
        let server = bindable
            .mcp
            .map(|pool| pool.server(bindable.space, given, deadline, bindable.cancel))
            .transpose()
            .map_err(|failed| failed.failure.message)?
            .flatten()
            .ok_or_else(|| {
                BindingError::NoMcpServer {
                    role: role.to_owned(),
                    server: given.to_owned(),
                }
                .to_string()
            })?;
        return bindings::mcp_binding(declared, &server, &active.revision.digest)
            .map_err(|error| error.to_string());
    }
    let declared = active.meta.uses.role(role).ok_or_else(|| {
        format!("app `{name}` declares no role `{role}` in meta.uses.connections or meta.uses.mcp")
    })?;
    let available = bindable
        .connections
        .map(Connections::available)
        .transpose()?
        .unwrap_or_default();
    let connection =
        bindings::find(declared, &available, given).map_err(|error| error.to_string())?;
    Ok(AppBinding {
        role: declared.name.clone(),
        service: declared.service.clone(),
        connection: connection.id,
        label: connection.label,
        identity: connection.identity,
        methods: declared
            .write
            .iter()
            .map(|method| method.as_str().to_owned())
            .collect(),
        revision: active.revision.digest,
        granted_at: 0,
    })
}

/// The binding of the messaging name `role` of the active revision of `name` to the session of
/// `holders` that holds it now, which `given` names by its id or title.
fn rebind_session(
    apps: &Apps,
    holders: &[Holder],
    name: &str,
    role: &str,
    given: &str,
) -> Result<AppBinding, String> {
    let active = apps
        .active(name)
        .map_err(|error| error.to_string())?
        .ok_or_else(|| format!("app `{name}` has no active revision"))?;
    if !active
        .meta
        .uses
        .message_targets()
        .iter()
        .any(|target| target == role)
    {
        return Err(format!(
            "app `{name}` declares no messaging name `{role}` in meta.uses.sessions.message"
        ));
    }
    let holder = holders
        .iter()
        .find(|holder| holder.name == role)
        .ok_or_else(|| BindingError::NoSession(role.to_owned()).to_string())?;
    if holder.session != given && holder.title != given {
        return Err(format!(
            "{role} is held by the session {:?} ({}), not {given:?}: name that session to bind it",
            holder.title, holder.session
        ));
    }
    Ok(bindings::session_binding(holder, &active.revision.digest))
}

/// `{ role: "<name>" }` of a publish's option `param`, such as `connections`.
fn chosen_by_role(
    arguments: &Map<String, Value>,
    helper: &str,
    param: &str,
) -> Result<BTreeMap<String, String>, ScriptError> {
    let Some(Value::Object(chosen)) = arguments.get(param) else {
        return Ok(BTreeMap::new());
    };
    chosen
        .iter()
        .map(|(role, given)| match given {
            Value::String(given) => Ok((role.clone(), given.clone())),
            _ => Err(ScriptError::new(
                ScriptErrorKind::Type,
                format!("{helper}() option '{param}.{role}' must be a string"),
            )),
        })
        .collect()
}

/// The roles' connections as a publish answers them.
fn bound_value(bound: &[AppBinding]) -> Value {
    bound
        .iter()
        .map(|binding| {
            (
                binding.role.clone(),
                json!({
                    "service": binding.service,
                    "connection": binding.connection,
                    "label": binding.label,
                    "identity": binding.identity,
                    "methods": binding.methods,
                }),
            )
        })
        .collect::<Map<String, Value>>()
        .into()
}

/// The draft in `dir`, read once, and its header.
fn draft(dir: &Path) -> Result<(Bundle, AppMeta), String> {
    let bundle = Bundle::read(dir).map_err(|error| error.to_string())?;
    let source = bundle.source().map_err(|error| error.to_string())?;
    let meta = parse_app(source).map_err(|error| error.to_string())?.meta;
    Ok((bundle, meta))
}

/// A revision of `name` named by its digest or a unique prefix of it, else the active one.
fn resolve_revision(apps: &Apps, name: &str, prefix: Option<&str>) -> Result<Revision, String> {
    let store = apps.store();
    let Some(prefix) = prefix else {
        return store
            .revision(name, None)
            .map_err(|error| error.to_string());
    };
    let history = store.history(name).map_err(|error| error.to_string())?;
    let mut matches = history
        .into_iter()
        .filter(|revision| revision.digest.starts_with(prefix));
    match (matches.next(), matches.next()) {
        (Some(revision), None) => Ok(revision),
        (Some(_), Some(_)) => Err(format!(
            "more than one revision of `{name}` starts with {prefix}: give more of the digest"
        )),
        (None, _) => Err(format!(
            "app `{name}` has no revision {prefix} in its history"
        )),
    }
}

/// Writes the app a bundled pack ships as `source`, such as `pstack/benny`, into a new directory
/// under `root`. Answers the `dir`, and as `revision` the active revision of the installed app of
/// that name, null when `space` sees none.
fn check_out_bundled(
    apps: &Apps,
    space: &SpaceContext,
    source: &str,
    root: &Path,
) -> Result<Value, ToolError> {
    let (app, files) = source
        .strip_prefix(caudra_pstack::NAME)
        .and_then(|rest| rest.strip_prefix(BUNDLED_SEPARATOR))
        .and_then(|app| Some((app, caudra_pstack::app_files(app)?)))
        .ok_or_else(|| {
            let shipped: Vec<String> = caudra_pstack::app_names()
                .iter()
                .map(|app| format!("{}{BUNDLED_SEPARATOR}{app}", caudra_pstack::NAME))
                .collect();
            format!("{source} {NO_BUNDLED_APP} {}", shipped.join(", "))
        })?;
    let bundle = Bundle::new(files).map_err(|error| error.to_string())?;
    let dir = free_dir(root, &source.replace(BUNDLED_SEPARATOR, "-"))?;
    bundle.write(&dir).map_err(|error| error.to_string())?;
    let active = match space.current()?.sees(ItemKind::App, app) {
        true => apps
            .store()
            .active(app)
            .map_err(|error| error.to_string())?,
        false => None,
    };
    let revision = active.map(|revision| revision.digest);
    Ok(json!({ "dir": dir, "revision": revision }))
}

/// The directory checkouts go in under `scratch`, made when missing, and refused when it is
/// anything but a directory of its own, such as a link out of scratch.
fn checkouts_root(scratch: &Path) -> Result<PathBuf, String> {
    let root = scratch.join(CHECKOUTS_DIR);
    fs::create_dir_all(scratch).map_err(|error| error.to_string())?;
    if let Err(error) = fs::create_dir(&root)
        && error.kind() != io::ErrorKind::AlreadyExists
    {
        return Err(error.to_string());
    }
    let metadata = fs::symlink_metadata(&root).map_err(|error| error.to_string())?;
    if !metadata.is_dir() {
        return Err(format!("{} {NOT_A_CHECKOUT_DIR}", root.display()));
    }
    Ok(root)
}

/// `root/<base>`, or the first `root/<base>-<n>` that does not exist yet.
fn free_dir(root: &Path, base: &str) -> Result<PathBuf, String> {
    (0..MAX_CHECKOUTS)
        .map(|attempt| match attempt {
            0 => root.join(base),
            _ => root.join(format!("{base}-{attempt}")),
        })
        .find(|dir| fs::symlink_metadata(dir).is_err())
        .ok_or_else(|| {
            format!(
                "{} already holds {MAX_CHECKOUTS} checkouts of {base}",
                root.display()
            )
        })
}

fn shadow(name: &str, taken: &BTreeSet<String>) -> Option<Shadow> {
    if is_reserved(name) {
        Some(Shadow::Builtin)
    } else if taken.contains(name) {
        Some(Shadow::Mcp)
    } else {
        None
    }
}

fn session_of(ctx: &ToolContext) -> Option<String> {
    ctx.session_id
        .as_ref()
        .map(|session| session.id().to_string())
}

/// Records the session that checked out or published the app, which only ranks sessions on the
/// apps page, so a failure is logged and the call still succeeds.
fn record_use(apps: &Apps, name: &str, session: Option<&str>, kind: SourceUse) {
    let Some(session) = session else {
        return;
    };
    if let Err(error) = apps.record_session_use(name, session, kind) {
        warn!(app = name, session, kind = kind.as_str(), %error, "could not record the session that used the app");
    }
}

/// What an app `ctx`'s agent runs reaches, within the limits of `space`.
fn host(
    ctx: &ToolContext,
    space: SpaceContext,
    secrets: SecretSources,
    connections: Option<Arc<dyn Connections>>,
    state_dir: Option<StateDir>,
) -> AgentAppHost {
    AgentAppHost::new(space, secrets, connections, ctx.cancel.clone()).serving_in(state_dir)
}

/// What the installed app `name` looks secrets up in when `ctx`'s agent calls it: those of the
/// app's own space, with the session's only while it works there too. Blocks.
fn app_secrets(ctx: &ToolContext, name: &str) -> Result<SecretSources, Refusal> {
    let home = match ctx.space.state_dir() {
        Some(state) => SpaceContext::enter_home(state, ItemKind::App, name)?,
        None => ctx.space.clone(),
    };
    let at_home = home.shown().space() == ctx.space.shown().space();
    Ok(SecretSources {
        session: ctx.secrets.clone().filter(|_| at_home),
        shell_env: SpaceShellEnv::of(&ctx.config.shell_env, &home),
    })
}

/// The installed apps an agent in `space` may know of. The space is asked once the names are
/// read: a tree read before them takes an app installed meanwhile for one of General's.
fn seen(apps: &Apps, space: &SpaceContext) -> Result<Vec<Installed>, String> {
    let view = LazyCell::new(|| space.current());
    let installed = apps.installed(|name| {
        view.as_ref()
            .is_ok_and(|view| view.sees(ItemKind::App, name))
    });
    if let Err(refusal) = view.as_ref() {
        return Err(refusal.to_string());
    }
    installed.map_err(|error| error.to_string())
}

/// Refuses the app `name` to an agent whose space may do less with it than `needs`, as an app
/// nobody installed when it may not know of it.
fn check_access(space: &SpaceContext, name: &str, needs: Access) -> Result<(), ToolError> {
    match space.current()?.access(ItemKind::App, name) {
        None => Err(not_installed(name)),
        Some(access) if access > needs => Err(too_little_access(name)),
        Some(_) => Ok(()),
    }
}

/// As [`check_access`], for a name that may be no app's. Blocks.
fn check_installed(
    apps: &Apps,
    space: &SpaceContext,
    name: &str,
    needs: Access,
) -> Result<(), ToolError> {
    let installed = apps.is_installed(name).map_err(|error| error.to_string())?;
    check_access(space, name, needs)?;
    match installed {
        true => Ok(()),
        false => Err(not_installed(name)),
    }
}

/// The space that gets the app `name` when an agent in `space` publishes it: its own, unless an
/// app of another space has the name. Blocks.
fn check_publish(apps: &Apps, space: &SpaceContext, name: &str) -> Result<SpaceId, ToolError> {
    let installed = apps.is_installed(name).map_err(|error| error.to_string())?;
    let view = space.current()?;
    match view.access(ItemKind::App, name) {
        _ if !installed => Ok(view.space()),
        Some(Access::Home) => Ok(view.space()),
        Some(_) => Err(too_little_access(name)),
        None => Err(AppError::NameTaken(name.to_owned()).to_string().into()),
    }
}

/// Refuses the draft in `dir` where the file tools would be refused to read all of it, before
/// anything in it is looked at.
async fn check_draft(ctx: &ToolContext, dir: &Path) -> Result<(), ToolError> {
    ctx.check_unasked(
        &dir.to_string_lossy(),
        PermissionResourceKind::Directory,
        PermissionResourceAccess::Read,
    )
    .await
}

/// The draft directory a call names, refused when it lies outside what this agent may read.
fn draft_arguments(
    ctx: &ToolContext,
    member: &str,
    params: &[&str],
    call: &ScriptCall,
) -> Result<(Map<String, Value>, PathBuf), ScriptError> {
    let helper = qualified(member);
    let arguments = bind(&helper, params, call)?;
    let dir = PathBuf::from(required_text(&arguments, &helper, DIR_PARAM)?);
    let dir = match dir.is_absolute() {
        true => dir,
        false => ctx.permissions.project_cwd().join(dir),
    };
    let intent = PermissionIntent::new(
        PermissionScopes::single(dir.display().to_string()),
        vec![PermissionResource {
            kind: PermissionResourceKind::Directory,
            value: dir.display().to_string(),
            access: Some(PermissionResourceAccess::Read),
            protected: false,
            requires_prompt: false,
            attributes: BTreeMap::new(),
        }],
        PermissionRisk::Low,
    );
    if let Some(refusal) = ctx.outside_read_roots(&intent) {
        return Err(ScriptError::new(ScriptErrorKind::Permission, refusal));
    }
    Ok((arguments, dir))
}

fn object_input(arguments: &Map<String, Value>, helper: &str) -> Result<Value, ScriptError> {
    match arguments.get(INPUT_PARAM) {
        None | Some(Value::Null) => Ok(Value::Object(Map::new())),
        Some(input @ Value::Object(_)) => Ok(input.clone()),
        Some(_) => Err(ScriptError::new(
            ScriptErrorKind::Type,
            format!("{helper}() argument '{INPUT_PARAM}' must be an object"),
        )),
    }
}

/// A tool call's one object of arguments, whether it arrives as the call's options or as its
/// only argument.
fn tool_input(name: &str, call: ScriptCall) -> Result<Value, ScriptError> {
    let ScriptCall {
        args,
        kwargs,
        name: tool,
        ..
    } = call;
    match <[Value; 1]>::try_from(args) {
        Ok([input @ Value::Object(_)]) if kwargs.is_empty() => Ok(input),
        Err(args) if args.is_empty() => Ok(Value::Object(kwargs)),
        _ => Err(ScriptError::new(
            ScriptErrorKind::Type,
            format!("{name}.{tool}() takes one input object"),
        )),
    }
}

/// How risky activating a revision is: one that reaches more than the active one is a medium
/// risk.
fn change_risk(widens: bool) -> PermissionRisk {
    match widens {
        true => PermissionRisk::Medium,
        false => PermissionRisk::Low,
    }
}

/// Asks as the `code` tool under `scope`, naming the app the call reaches.
fn code_permission(
    scope: String,
    app: &str,
    access: PermissionResourceAccess,
    risk: PermissionRisk,
    context: String,
) -> Permission {
    Permission::ask(
        ToolKey::native(CODE_TOOL_NAME),
        app_intent(scope, app, access, risk),
        Some(code_identity()),
    )
    .with_context(context)
}

/// The scope a call of `tool` of the app `name` asks under, as a rule names it.
fn tool_scope(name: &str, tool: &str) -> String {
    format!("{APP_SCOPE_PREFIX}{name}.{tool}")
}

/// A tool call's intent, as a call of the app `name` asks it.
fn tool_intent(name: &str, spec: &ToolSpec) -> PermissionIntent {
    let access = match spec.read_only {
        true => PermissionResourceAccess::Read,
        false => PermissionResourceAccess::Write,
    };
    let risk = match spec.destructive {
        true => PermissionRisk::Medium,
        false => PermissionRisk::Low,
    };
    app_intent(tool_scope(name, &spec.name), name, access, risk)
}

/// Why `rules`, the user's global permissions, refuse the web UI calling `spec` of the app
/// `name`, or `None` when they do not. Nobody is asked: the page confirms a tool that writes
/// itself, so a rule that allows the call still leaves that confirmation to the page.
pub fn web_call_refusal(
    rules: PermissionsConfig,
    name: &str,
    spec: &ToolSpec,
    input: &Value,
) -> Option<String> {
    let permissions = PermissionManager::new_nonpersistent(rules, PathBuf::new(), Arc::default());
    let intent = tool_intent(name, spec);
    permissions
        .refusal_unasked(
            &ToolKey::native(CODE_TOOL_NAME),
            &intent.scopes,
            Some(&intent),
            input,
            Some(code_identity()),
            false,
            None,
        )
        .map(|refusal| refusal.to_string())
}

/// Why `rules`, the user's global permissions, refuse the web UI rolling the app `name` back as
/// `plan` reads, or `None` when they do not. Nobody is asked: the page confirms a rollback that
/// widens what the app reaches itself.
pub fn web_rollback_refusal(
    rules: PermissionsConfig,
    name: &str,
    plan: &RollbackPlan,
) -> Option<String> {
    let permissions = PermissionManager::new_nonpersistent(rules, PathBuf::new(), Arc::default());
    let intent = app_intent(
        rollback_scope(name),
        name,
        PermissionResourceAccess::Write,
        change_risk(plan.widens),
    );
    permissions
        .refusal_unasked(
            &ToolKey::native(CODE_TOOL_NAME),
            &intent.scopes,
            Some(&intent),
            &Value::Null,
            Some(code_identity()),
            false,
            None,
        )
        .map(|refusal| refusal.to_string())
}

/// Why `rules`, the user's global permissions, refuse a trigger running `spec`, the handler of
/// the app `name`, with `input`, or `None` when they do not. No one is there to answer a trigger,
/// so a rule that asks refuses it as a deny does; a call no rule settles runs.
pub fn trigger_refusal(
    rules: PermissionsConfig,
    name: &str,
    spec: &ToolSpec,
    input: &Value,
) -> Option<String> {
    let permissions = PermissionManager::new_nonpersistent(rules, PathBuf::new(), Arc::default());
    let intent = tool_intent(name, spec);
    match permissions.standing_unasked(
        &ToolKey::native(CODE_TOOL_NAME),
        &intent,
        input,
        Some(code_identity()),
        false,
    ) {
        UnaskedStanding::Denies(error) => Some(error.to_string()),
        UnaskedStanding::Asks(PromptReason::AskRule { origin, pattern }) => Some(format!(
            "{TRIGGER_ASKED} {}: the {} rule `{pattern}` asks first",
            tool_scope(name, &spec.name),
            origin.label()
        )),
        UnaskedStanding::Asks(_) => {
            Some(format!("{TRIGGER_ASKED} {}", tool_scope(name, &spec.name)))
        }
        UnaskedStanding::Allows | UnaskedStanding::Unsettled => None,
    }
}

fn code_identity() -> (PermissionSubject, PermissionExecutorKind) {
    (
        PermissionSubject::Native {
            owner: native::OWNER.into(),
            contract: native::code::permission_contract().into(),
        },
        PermissionExecutorKind::Native,
    )
}

fn app_intent(
    scope: String,
    app: &str,
    access: PermissionResourceAccess,
    risk: PermissionRisk,
) -> PermissionIntent {
    PermissionIntent::new(
        PermissionScopes::single(scope),
        vec![PermissionResource {
            kind: PermissionResourceKind::Custom {
                name: APP_RESOURCE.to_owned(),
            },
            value: app.to_owned(),
            access: Some(access),
            protected: false,
            requires_prompt: false,
            attributes: BTreeMap::new(),
        }],
        risk,
    )
}

/// A management call that asks nothing.
fn local_plan(
    member: &str,
    arguments: Map<String, Value>,
    read_only: bool,
    run: CallRun,
) -> HostCallPlan {
    HostCallPlan {
        row: row(member, arguments),
        permission: Permission::none(),
        read_only,
        run,
    }
}

fn row(member: &str, arguments: Map<String, Value>) -> CodeCall {
    CodeCall {
        server: APPS_MODULE.to_owned(),
        tool: member.to_owned(),
        called_as: qualified(member),
        input: Value::Object(arguments),
        ..CodeCall::default()
    }
}

fn answer(value: Value, logs: &[String]) -> (McpOutput, Value) {
    let rendered = serde_json::to_string_pretty(&value).unwrap_or_default();
    let output = McpOutput {
        blocks: vec![McpBlock::Text {
            text: with_logs(rendered, logs),
        }],
        structured: Some(value.clone()),
        ..McpOutput::default()
    };
    (output, value)
}

fn with_logs(text: String, logs: &[String]) -> String {
    match logs.is_empty() {
        true => text,
        false => format!("{text}\nlog:\n{}", logs.join("\n")),
    }
}

fn run_value(record: &RunRecord) -> Value {
    let effects = record.effects.as_deref().map(|effects| {
        serde_json::from_str(effects).unwrap_or_else(|_| Value::String(effects.to_owned()))
    });
    json!({
        "run": record.id.to_string(),
        "tool": record.tool,
        "revision": record.revision,
        "principal": record.principal,
        "principal_id": record.principal_id,
        "occurrence": record.occurrence,
        "status": record.status,
        "outcome": record.outcome,
        "effects": effects,
        "started_at": record.started_at,
        "finished_at": record.finished_at,
    })
}

fn tool_view(spec: &ToolSpec) -> ToolView {
    ToolView {
        name: spec.name.clone(),
        title: None,
        description: spec.description.clone(),
        input_schema: spec.input.clone(),
        output_schema: spec.output.clone(),
        read_only: spec.read_only,
    }
}

fn declaration(view: &AppView) -> Declaration {
    let tools: Vec<ToolView> = view.installed.meta.tools.iter().map(tool_view).collect();
    let methods: Vec<(&str, &ToolView)> = tools
        .iter()
        .map(|tool| (tool.name.as_str(), tool))
        .collect();
    Declaration {
        namespace: view.name().to_owned(),
        text: namespace_declaration(view.name(), APP_INTERFACE, &methods),
    }
}

fn binding(view: &AppView) -> Value {
    json!({ BINDING_APP: view.name(), BINDING_REVISION: view.installed.revision.digest })
}

/// What an app's binding is keyed by: its namespace, or for a shadowed app, which has none, a
/// key no namespace can take.
fn binding_key(name: &str, shadowed: bool) -> String {
    match shadowed {
        false => name.to_owned(),
        true => format!("{APP_SCOPE_PREFIX}{name}"),
    }
}

fn short(digest: &str) -> &str {
    &digest[..digest.floor_char_boundary(SHORT_DIGEST)]
}

fn qualified(member: &str) -> String {
    format!("{APPS_MODULE}.{member}")
}

fn not_installed(name: &str) -> ToolError {
    ToolError::new(
        ToolFailure::NotFound,
        format!("No app `{name}` is installed. apps.list() shows the installed apps."),
    )
}

fn no_app(name: &str) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Value, not_installed(name).message)
        .with_code(ErrorCode::NotFound)
}

fn too_little_access(name: &str) -> ToolError {
    ToolError::new(
        ToolFailure::Denied,
        format!("App `{name}` {TOO_LITTLE_ACCESS}"),
    )
}

fn no_tool(name: &str, tool: &str, meta: &AppMeta) -> String {
    let tools: Vec<&str> = meta.tools.iter().map(|tool| tool.name.as_str()).collect();
    format!(
        "App `{name}` has no tool `{tool}`. Its tools: {}",
        tools.join(", ")
    )
}

fn runtime(message: String) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Runtime, message)
}

fn other(message: String) -> CallFailure {
    CallFailure::new(ToolFailure::Other, message)
}

fn failure(error: InvokeError) -> CallFailure {
    if let InvokeError::RevisionChanged { name, active, .. } = &error {
        return other(format!(
            "`{name}` {GONE}. It was published again as revision {} after the call was approved.",
            short(active)
        ));
    }
    let kind = match error {
        InvokeError::NotInstalled(_) | InvokeError::UnknownTool { .. } => ToolFailure::NotFound,
        InvokeError::InputTooLarge { .. } | InvokeError::InvalidInput(_) => {
            ToolFailure::InvalidInput
        }
        _ => ToolFailure::Other,
    };
    CallFailure::new(kind, error.to_string())
}

impl HostModule for AppsModule {
    fn doc(&self) -> &'static ModuleDoc {
        &DOC
    }

    fn unavailable(&self) -> Option<String> {
        self.service.as_ref().err().cloned()
    }

    fn dynamic_help(&self, topic: &str) -> Option<String> {
        match topic.split_once('.') {
            Some((name, tool)) => self.app_help(name, Some(tool)),
            None => self.app_help(topic, None),
        }
    }

    fn index_lines(&self) -> Vec<String> {
        self.reachable()
            .map(|view| {
                format!(
                    "{}: app, {} tools (revision {})",
                    view.name(),
                    view.installed.meta.tools.len(),
                    short(&view.installed.revision.digest)
                )
            })
            .collect()
    }

    fn global(&self, name: &str) -> Option<ScriptName> {
        (name == APPS_MODULE || self.reachable().any(|view| view.name() == name))
            .then_some(ScriptName::Namespace)
    }

    fn declarations(&self) -> Vec<Declaration> {
        self.reachable()
            .map(declaration)
            .chain([DOC.declaration()])
            .collect()
    }

    fn namespaces(&self) -> Vec<String> {
        self.reachable()
            .map(|view| view.name().to_owned())
            .chain([APPS_MODULE.to_owned()])
            .collect()
    }

    /// Every installed app, shadowed or not, is bound to its revision, so a resumed run's calls
    /// reach only the revisions it started with.
    fn bindings(&self) -> Vec<(String, Value)> {
        self.views
            .iter()
            .map(|view| {
                (
                    binding_key(view.name(), view.shadow.is_some()),
                    binding(view),
                )
            })
            .collect()
    }

    /// `apps.call` reaches the app it names, which a resumed run holds to the revision it
    /// started with, as it does a call through the app's own namespace.
    fn reached(&self, call: &ScriptCall, started: &BTreeMap<String, Value>) -> Option<String> {
        if call.namespace.as_deref() != Some(APPS_MODULE) || call.name != CALL {
            return None;
        }
        let helper = qualified(CALL);
        let arguments = bind(&helper, CALL_PARAMS, call).ok()?;
        let name = text(&arguments, &helper, NAME_PARAM).ok()??;
        if let Some(view) = self.view(&name) {
            return Some(binding_key(&name, view.shadow.is_some()));
        }
        [false, true]
            .into_iter()
            .map(|shadowed| binding_key(&name, shadowed))
            .find(|key| {
                started
                    .get(key)
                    .is_some_and(|binding| binding[BINDING_APP] == name.as_str())
            })
    }

    fn replay_safe(&self, namespace: &str, name: &str) -> bool {
        if namespace == APPS_MODULE {
            return DOC.member(name).is_some_and(|member| member.replay_safe);
        }
        self.reachable()
            .find(|view| view.name() == namespace)
            .and_then(|view| view.installed.meta.tool(name))
            .is_some_and(|tool| tool.read_only)
    }

    fn prepare(&self, ctx: &ToolContext, call: ScriptCall) -> Prepared {
        let namespace = match call.namespace.clone() {
            Some(namespace) => namespace,
            None => return Prepared::Plan(Err(no_app(&call.name))),
        };
        if namespace != APPS_MODULE {
            let tool = call.name.clone();
            let called_as = format!("{namespace}.{tool}");
            let planned = tool_input(&namespace, call)
                .and_then(|input| self.call_plan(ctx, &namespace, &tool, input, called_as));
            return Prepared::Plan(planned.map(Box::new));
        }
        let planned = match call.name.as_str() {
            LIST => Ok(self.listing()),
            CHECKOUT => self.checkout(ctx, &call),
            VALIDATE => self.validate(ctx, &call),
            TEST => self.test(ctx, &call),
            TRY => return self.try_draft(ctx, &call),
            PUBLISH => return self.publish(ctx, &call),
            ROLLBACK => return self.rollback(ctx, &call),
            BIND => return self.bind(ctx, &call),
            LOGS => self.logs(&call),
            OPEN => self.open_ui(ctx, &call),
            CALL => {
                let helper = qualified(CALL);
                bind(&helper, CALL_PARAMS, &call).and_then(|arguments| {
                    let name = required_text(&arguments, &helper, NAME_PARAM)?;
                    let tool = required_text(&arguments, &helper, TOOL_PARAM)?;
                    let input = object_input(&arguments, &helper)?;
                    self.call_plan(ctx, &name, &tool, input, format!("{helper}({name}.{tool})"))
                })
            }
            name => Err(ScriptError::new(
                ScriptErrorKind::Attribute,
                DOC.no_member(name),
            )),
        };
        Prepared::Plan(planned.map(Box::new))
    }
}

#[cfg(test)]
mod tests {
    use caudra_apps::Sessions;
    use caudra_config::{Effect, PermissionRule};
    use serde_json::json;
    use test_case::test_case;

    use super::*;
    use crate::AgentMode;
    use crate::tools::test_support::stub_ctx;

    const APP: &str = "standup";
    const TOOL: &str = "add_note";
    const READ_TOOL: &str = "notes";
    const NEW_TOOL: &str = "remove_note";
    const TRIGGER: &str = "nightly";
    const NEW_TRIGGER: &str = "hourly";
    const DAILY: &str = "@daily";
    const HOURLY: &str = "@hourly";
    const ROOT: &str = "/srv/work";
    const OTHER_ROOT: &str = "/srv/other";
    const TARGET: &str = "@peer_ci-watch";
    const OTHER_TARGET: &str = "@peer_deploys";
    const DIGEST: &str = "0123456789abcdef0123456789abcdef";
    const NEXT_DIGEST: &str = "fedcba9876543210fedcba9876543210";
    const ORIGIN: &str = "https://status.example.com";
    const NEW_ORIGIN: &str = "https://api.example.com";
    const SECRET: &str = "STATUS_TOKEN";
    const MCP_SERVER: &str = "github";
    const SHADOWED_APP: &str = "github";
    const BUILTIN_APP: &str = "history";

    #[test]
    fn a_rollback_approval_names_who_each_connection_signed_in_as() {
        let plan = |identity: &str| RollbackPlan {
            target: Revision {
                digest: DIGEST.to_owned(),
                tree: DIGEST.to_owned(),
                published_at: 0,
                state_version: 0,
            },
            active: NEXT_DIGEST.to_owned(),
            context: String::new(),
            widens: true,
            bindings: vec![AppBinding {
                role: TOOL.to_owned(),
                service: MCP_SERVER.to_owned(),
                connection: TARGET.to_owned(),
                label: ORIGIN.to_owned(),
                identity: identity.to_owned(),
                methods: Vec::new(),
                revision: DIGEST.to_owned(),
                granted_at: 0,
            }],
            read: Vec::new(),
        };
        assert_ne!(plan(TARGET).approval(APP), plan(OTHER_TARGET).approval(APP));
    }

    fn spec(name: &str, read_only: bool) -> ToolSpec {
        ToolSpec {
            name: name.to_owned(),
            description: format!("Runs {name}. More detail."),
            input: json!({
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"],
                "additionalProperties": false,
            }),
            output: Some(
                json!({ "type": "object", "properties": { "count": { "type": "integer" } } }),
            ),
            read_only,
            destructive: false,
        }
    }

    fn destructive(name: &str) -> ToolSpec {
        ToolSpec {
            destructive: true,
            ..spec(name, false)
        }
    }

    #[test_case(Effect::Deny, true ; "a_deny_refuses_it")]
    #[test_case(Effect::Allow, false ; "an_allow_leaves_it_to_the_page")]
    #[test_case(Effect::Ask, false ; "an_ask_leaves_it_to_the_page")]
    fn a_rule_naming_the_app_settles_only_a_refusal_of_a_web_call(effect: Effect, refused: bool) {
        let rules = PermissionsConfig {
            rules: vec![PermissionRule {
                tool: ToolKey::native(CODE_TOOL_NAME),
                scope: Some(APP.to_owned()),
                effect,
            }],
            ..PermissionsConfig::default()
        };

        let refusal = web_call_refusal(rules, APP, &spec(TOOL, false), &json!({}));

        assert_eq!(refusal.is_some(), refused, "{refusal:?}");
    }

    #[test_case(Effect::Deny, true ; "a_deny_refuses_it")]
    #[test_case(Effect::Ask, true ; "an_ask_refuses_it")]
    #[test_case(Effect::Allow, false ; "an_allow_runs_it")]
    fn a_rule_naming_the_app_refuses_a_trigger_unless_it_allows(effect: Effect, refused: bool) {
        let rules = PermissionsConfig {
            rules: vec![PermissionRule {
                tool: ToolKey::native(CODE_TOOL_NAME),
                scope: Some(APP.to_owned()),
                effect,
            }],
            ..PermissionsConfig::default()
        };

        let refusal = trigger_refusal(rules, APP, &spec(TOOL, false), &json!({}));

        assert_eq!(refusal.is_some(), refused, "{refusal:?}");
        if effect == Effect::Ask {
            let refusal = refusal.unwrap();
            assert!(refusal.starts_with(TRIGGER_ASKED), "{refusal}");
            assert!(refusal.contains(&tool_scope(APP, TOOL)), "{refusal}");
            assert!(refusal.contains("rule `"), "{refusal}");
        }
    }

    #[test]
    fn a_trigger_no_rule_settles_runs() {
        let refusal = trigger_refusal(
            PermissionsConfig::default(),
            APP,
            &spec(TOOL, false),
            &json!({}),
        );

        assert_eq!(refusal, None);
    }

    fn meta(name: &str, http: &[&str], secrets: &[&str], tools: Vec<ToolSpec>) -> AppMeta {
        AppMeta {
            name: name.to_owned(),
            description: format!("The {name} app."),
            tools,
            uses: caudra_apps::Uses {
                http: http.iter().map(|origin| (*origin).to_owned()).collect(),
                secrets: secrets.iter().map(|secret| (*secret).to_owned()).collect(),
                connections: Vec::new(),
                sessions: None,
                notify: false,
                decisions: false,
                models: false,
                embeddings: false,
                mcp: Vec::new(),
            },
            state_version: 0,
            triggers: Vec::new(),
            commission_finished: false,
        }
    }

    fn schedule(name: &str, cron: &str) -> TriggerSpec {
        TriggerSpec {
            name: name.to_owned(),
            kind: TriggerKind::Schedule {
                cron: cron.to_owned(),
                timezone: None,
            },
        }
    }

    fn with_reach(triggers: Vec<TriggerSpec>, roots: &[&str]) -> AppMeta {
        let mut meta = meta(APP, &[], &[], vec![spec(TOOL, false)]);
        meta.triggers = triggers;
        meta.uses.sessions = (!roots.is_empty()).then(|| Sessions {
            cwd: roots.iter().map(|root| (*root).to_owned()).collect(),
            message: Vec::new(),
        });
        meta
    }

    fn messaging(targets: &[&str]) -> AppMeta {
        let mut meta = meta(APP, &[], &[], vec![spec(TOOL, false)]);
        meta.uses.sessions = Some(Sessions {
            cwd: Vec::new(),
            message: targets.iter().map(|target| (*target).to_owned()).collect(),
        });
        meta
    }

    #[test_case(&[TARGET], false ; "the_same_session")]
    #[test_case(&[TARGET, OTHER_TARGET], true ; "another_session")]
    #[test_case(&[OTHER_TARGET], true ; "a_changed_session")]
    #[test_case(&[], false ; "no_session")]
    fn a_session_to_message_widens_a_revision(targets: &[&str], expected: bool) {
        let before = messaging(&[TARGET]);
        let next = messaging(targets);

        let context = publish_context(&next, NEXT_DIGEST, Some((DIGEST, &before)), &[]);

        assert_eq!(widens(&before, &next), expected);
        for target in targets.iter().filter(|target| **target != TARGET) {
            assert!(
                context.contains(&format!("+ {SESSION_TARGET} {target}")),
                "{context}"
            );
        }
    }

    #[test_case(false, true, true ; "a_new_handler")]
    #[test_case(true, true, false ; "the_same_handler")]
    #[test_case(true, false, false ; "a_dropped_handler")]
    fn a_handler_for_commissions_ending_widens_a_revision(
        before_handles: bool,
        next_handles: bool,
        expected: bool,
    ) {
        let mut before = with_reach(vec![schedule(TRIGGER, DAILY)], &[ROOT]);
        before.commission_finished = before_handles;
        let mut next = before.clone();
        next.commission_finished = next_handles;

        let context = publish_context(&next, NEXT_DIGEST, Some((DIGEST, &before)), &[]);

        assert_eq!(widens(&before, &next), expected);
        let shown = match (before_handles, next_handles) {
            (false, true) => Some('+'),
            (true, false) => Some('-'),
            _ => None,
        };
        if let Some(mark) = shown {
            assert!(
                context.contains(&format!("{mark} {FINISHED_HANDLER}")),
                "{context}"
            );
        }
    }

    #[test_case(false, true, Some('+') ; "notifying_now")]
    #[test_case(true, true, None ; "notifying_still")]
    #[test_case(true, false, Some('-') ; "notifying_no_more")]
    fn notifications_widen_a_revision(
        before_notifies: bool,
        next_notifies: bool,
        shown: Option<char>,
    ) {
        let mut before = with_reach(vec![schedule(TRIGGER, DAILY)], &[ROOT]);
        before.uses.notify = before_notifies;
        let mut next = before.clone();
        next.uses.notify = next_notifies;

        let context = publish_context(&next, NEXT_DIGEST, Some((DIGEST, &before)), &[]);

        assert_eq!(widens(&before, &next), shown == Some('+'));
        if let Some(mark) = shown {
            assert!(context.contains(&format!("{mark} {NOTIFY}")), "{context}");
        }
    }

    #[test_case(false, true, Some('+') ; "embedding_now")]
    #[test_case(true, true, None ; "embedding_still")]
    #[test_case(true, false, Some('-') ; "embedding_no_more")]
    fn embeddings_widen_a_revision(before_embeds: bool, next_embeds: bool, shown: Option<char>) {
        let mut before = meta(APP, &[], &[], vec![spec(TOOL, false)]);
        before.uses.embeddings = before_embeds;
        let mut next = before.clone();
        next.uses.embeddings = next_embeds;

        let context = publish_context(&next, NEXT_DIGEST, Some((DIGEST, &before)), &[]);

        assert_eq!(widens(&before, &next), shown == Some('+'));
        if let Some(mark) = shown {
            assert!(
                context.contains(&format!("{mark} {EMBEDDINGS}")),
                "{context}"
            );
        }
    }

    #[test_case(false, true, Some('+') ; "deciding_now")]
    #[test_case(true, true, None ; "deciding_still")]
    #[test_case(true, false, Some('-') ; "deciding_no_more")]
    fn decisions_widen_a_revision(before_decides: bool, next_decides: bool, shown: Option<char>) {
        let mut before = meta(APP, &[], &[], vec![spec(TOOL, false)]);
        before.uses.decisions = before_decides;
        let mut next = before.clone();
        next.uses.decisions = next_decides;

        let context = publish_context(&next, NEXT_DIGEST, Some((DIGEST, &before)), &[]);

        assert_eq!(widens(&before, &next), shown == Some('+'));
        if let Some(mark) = shown {
            assert!(
                context.contains(&format!("{mark} {DECISIONS}")),
                "{context}"
            );
        }
    }

    #[test_case(false, true, Some('+') ; "asking_models_now")]
    #[test_case(true, true, None ; "asking_models_still")]
    #[test_case(true, false, Some('-') ; "asking_models_no_more")]
    fn models_widen_a_revision(before_asks: bool, next_asks: bool, shown: Option<char>) {
        let mut before = meta(APP, &[], &[], vec![spec(TOOL, false)]);
        before.uses.models = before_asks;
        let mut next = before.clone();
        next.uses.models = next_asks;

        let context = publish_context(&next, NEXT_DIGEST, Some((DIGEST, &before)), &[]);

        assert_eq!(widens(&before, &next), shown == Some('+'));
        if let Some(mark) = shown {
            assert!(context.contains(&format!("{mark} {MODELS}")), "{context}");
        }
    }

    #[test_case(vec![schedule(TRIGGER, DAILY)], &[ROOT], false ; "the_same_trigger")]
    #[test_case(vec![schedule(TRIGGER, HOURLY)], &[ROOT], true ; "a_trigger_that_fires_otherwise")]
    #[test_case(vec![schedule(TRIGGER, DAILY), schedule(NEW_TRIGGER, DAILY)], &[ROOT], true ; "a_new_trigger")]
    #[test_case(Vec::new(), &[ROOT], false ; "a_dropped_trigger")]
    #[test_case(vec![schedule(TRIGGER, DAILY)], &[ROOT, OTHER_ROOT], true ; "another_session_root")]
    #[test_case(vec![schedule(TRIGGER, DAILY)], &[OTHER_ROOT], true ; "a_changed_session_root")]
    #[test_case(vec![schedule(TRIGGER, DAILY)], &[], false ; "no_sessions")]
    fn triggers_and_sessions_widen_a_revision(
        triggers: Vec<TriggerSpec>,
        roots: &[&str],
        expected: bool,
    ) {
        let before = with_reach(vec![schedule(TRIGGER, DAILY)], &[ROOT]);
        assert_eq!(widens(&before, &with_reach(triggers, roots)), expected);
    }

    #[test]
    fn a_new_revision_shows_its_triggers_and_session_roots() {
        let previous = with_reach(vec![schedule(TRIGGER, DAILY)], &[ROOT]);
        let next = with_reach(vec![schedule(NEW_TRIGGER, HOURLY)], &[OTHER_ROOT]);
        let context = publish_context(&next, NEXT_DIGEST, Some((DIGEST, &previous)), &[]);
        assert!(
            context.contains(&format!("+ {SESSION_ROOT} {OTHER_ROOT}")),
            "{context}"
        );
        assert!(
            context.contains(&format!("- {SESSION_ROOT} {ROOT}")),
            "{context}"
        );
        assert!(
            context.contains(&format!(
                "+ trigger {NEW_TRIGGER} (schedule `{HOURLY}` in {SYSTEM_ZONE})"
            )),
            "{context}"
        );
        assert!(
            context.contains(&format!("- trigger {TRIGGER}")),
            "{context}"
        );
    }

    fn installed(name: &str, digest: &str) -> Installed {
        Installed {
            revision: Revision {
                digest: digest.to_owned(),
                tree: String::new(),
                published_at: 0,
                state_version: 0,
            },
            meta: Arc::new(meta(
                name,
                &[ORIGIN],
                &[],
                vec![spec(TOOL, false), spec(READ_TOOL, true)],
            )),
        }
    }

    fn module(apps: &[(&str, &str)]) -> AppsModule {
        AppsModule::over(
            None,
            Err(NO_STATE.to_owned()),
            None,
            None,
            apps.iter()
                .map(|(name, digest)| installed(name, digest))
                .collect(),
            BTreeSet::from([MCP_SERVER.to_owned(), APPS_MODULE.to_owned()]),
        )
    }

    fn call(namespace: &str, name: &str, args: Vec<Value>) -> ScriptCall {
        ScriptCall {
            namespace: Some(namespace.to_owned()),
            name: name.to_owned(),
            args,
            kwargs: Map::new(),
            timeout: None,
            key: None,
        }
    }

    #[test]
    fn an_app_is_declared_as_a_namespace_typed_from_its_schemas() {
        let declarations = module(&[(APP, DIGEST)]).declarations();
        let app = declarations
            .iter()
            .find(|declaration| declaration.namespace == APP)
            .unwrap();
        assert_eq!(
            app.text,
            "declare namespace standup {\n  interface App {\n    /** Runs add_note. */\n    add_note(input: add_note_input): Promise<{ count?: number; [key: string]: any }>;\n    /** Runs notes. */\n    notes(input: notes_input): Promise<{ count?: number; [key: string]: any }>;\n  }\n  interface add_note_input {\n    text: string;\n  }\n  interface notes_input {\n    text: string;\n  }\n}\ndeclare const standup: standup.App;\n"
        );
        assert!(
            declarations
                .iter()
                .any(|declaration| declaration.namespace == APPS_MODULE)
        );
    }

    #[test_case(SHADOWED_APP, Some(Shadow::Mcp) ; "an_mcp_server_shadows_the_app")]
    #[test_case(BUILTIN_APP, Some(Shadow::Builtin) ; "a_builtin_module_shadows_the_app")]
    #[test_case(APP, None ; "a_free_name_is_the_apps_own")]
    fn builtin_and_mcp_names_win_over_an_app(name: &str, expected: Option<Shadow>) {
        let module = module(&[(name, DIGEST)]);
        assert_eq!(module.view(name).unwrap().shadow, expected);
        let reachable = expected.is_none();
        assert_eq!(module.global(name).is_some(), reachable);
        assert_eq!(module.namespaces().contains(&name.to_owned()), reachable);
        assert_eq!(
            module.list()[0]["shadowed_by"],
            json!(expected.map(Shadow::as_str))
        );
    }

    #[test]
    fn a_namespace_is_bound_to_the_active_revision() {
        let before = module(&[(APP, DIGEST)]).bindings();
        let after = module(&[(APP, NEXT_DIGEST)]).bindings();
        assert_eq!(before[0].1[BINDING_REVISION], DIGEST);
        assert_ne!(before, after);
    }

    #[test_case(APP, APP ; "an_app_reached_by_its_name")]
    #[test_case(SHADOWED_APP, "app:github" ; "a_shadowed_app_by_a_key_no_namespace_takes")]
    fn apps_call_reaches_the_app_it_names(name: &str, key: &str) {
        let module = module(&[(name, DIGEST)]);
        let call = call(APPS_MODULE, CALL, vec![json!(name), json!(TOOL)]);
        assert_eq!(
            module.reached(&call, &BTreeMap::new()).as_deref(),
            Some(key)
        );
    }

    #[test_case(SHADOWED_APP ; "an_mcp_server")]
    #[test_case(BUILTIN_APP ; "a_builtin_module")]
    fn a_shadowed_app_is_bound_to_its_active_revision(name: &str) {
        let before = module(&[(name, DIGEST)]).bindings();
        let after = module(&[(name, NEXT_DIGEST)]).bindings();
        assert_eq!(before[0].0, format!("{APP_SCOPE_PREFIX}{name}"));
        assert_eq!(before[0].1[BINDING_REVISION], DIGEST);
        assert_ne!(before, after);
    }

    #[test]
    fn a_resumed_call_still_reaches_an_app_unpublished_since() {
        let module = module(&[]);
        let started = BTreeMap::from([(APP.to_owned(), json!({ BINDING_APP: APP }))]);
        let call = call(APPS_MODULE, CALL, vec![json!(APP), json!(TOOL)]);
        assert_eq!(module.reached(&call, &started), Some(APP.to_owned()));
    }

    #[test_case(APP, READ_TOOL, true ; "a_read_only_tool")]
    #[test_case(APP, TOOL, false ; "a_writing_tool")]
    #[test_case(APPS_MODULE, LIST, true ; "listing")]
    #[test_case(APPS_MODULE, PUBLISH, false ; "publishing")]
    fn only_read_only_tools_are_replay_safe(namespace: &str, name: &str, safe: bool) {
        assert_eq!(module(&[(APP, DIGEST)]).replay_safe(namespace, name), safe);
    }

    #[test]
    fn a_new_app_lists_everything_it_may_reach() {
        let next = meta(APP, &[ORIGIN], &[SECRET], vec![spec(TOOL, false)]);
        assert_eq!(
            publish_context(&next, DIGEST, None, &[]),
            format!(
                "Publishes the new app `standup` at revision 0123456789ab\n+ http {ORIGIN}\n+ secret {SECRET}\n+ tool {TOOL} (writes)"
            )
        );
    }

    #[test]
    fn a_new_revision_shows_what_it_gains_and_drops() {
        let previous = meta(
            APP,
            &[ORIGIN],
            &[SECRET],
            vec![spec(TOOL, true), spec(READ_TOOL, true)],
        );
        let next = meta(APP, &[NEW_ORIGIN], &[SECRET], vec![spec(TOOL, false)]);
        assert_eq!(
            publish_context(&next, NEXT_DIGEST, Some((DIGEST, &previous)), &[]),
            format!(
                "Publishes the app `standup`: revision 0123456789ab -> fedcba987654\n+ http {NEW_ORIGIN}\n- http {ORIGIN}\n~ tool {TOOL} was read-only, now writes\n- tool {READ_TOOL}"
            )
        );
    }

    #[test]
    fn an_unchanged_reach_says_so() {
        let same = meta(APP, &[ORIGIN], &[], vec![spec(TOOL, false)]);
        assert!(
            publish_context(&same, NEXT_DIGEST, Some((DIGEST, &same)), &[])
                .ends_with("\nNo capability changes")
        );
    }

    #[test_case(&[NEW_ORIGIN], &[], vec![spec(TOOL, false), spec(READ_TOOL, true)], true ; "a_new_origin")]
    #[test_case(&[], &[SECRET], vec![spec(TOOL, false), spec(READ_TOOL, true)], true ; "a_new_secret")]
    #[test_case(&[], &[], vec![spec(TOOL, false), spec(READ_TOOL, true), spec(NEW_TOOL, true)], true ; "a_new_tool")]
    #[test_case(&[], &[], vec![spec(TOOL, false), spec(READ_TOOL, false)], true ; "a_read_only_tool_that_now_writes")]
    #[test_case(&[], &[], vec![destructive(TOOL), spec(READ_TOOL, true)], true ; "a_tool_that_now_destroys")]
    #[test_case(&[], &[], vec![spec(TOOL, false), spec(READ_TOOL, true)], false ; "the_same_reach")]
    #[test_case(&[], &[], vec![spec(TOOL, true), spec(READ_TOOL, true)], false ; "a_tool_that_now_only_reads")]
    #[test_case(&[], &[], vec![spec(TOOL, false)], false ; "a_dropped_tool")]
    fn a_revision_widens_when_it_may_reach_more(
        http: &[&str],
        secrets: &[&str],
        tools: Vec<ToolSpec>,
        expected: bool,
    ) {
        let before = meta(
            APP,
            &[ORIGIN],
            &[],
            vec![spec(TOOL, false), spec(READ_TOOL, true)],
        );
        let origins: Vec<&str> = [ORIGIN].into_iter().chain(http.iter().copied()).collect();
        let next = meta(APP, &origins, secrets, tools);
        assert_eq!(widens(&before, &next), expected);
    }

    #[test]
    fn a_long_source_diff_is_cut_for_the_prompt() {
        let after: String = (0..MAX_DIFF_LINES * 2)
            .map(|line| format!("const line{line} = {line};\n"))
            .collect();
        let diff = source_diff("", &after, DRAFT_SOURCE);
        assert!(diff.starts_with(&format!("--- {ACTIVE_SOURCE}\n+++ {DRAFT_SOURCE}\n")));
        assert_eq!(diff.lines().count(), MAX_DIFF_LINES + 1);
        assert!(
            diff.len() <= MAX_DIFF_BYTES + MAX_DIFF_LINE_BYTES,
            "{}",
            diff.len()
        );
        assert!(diff.ends_with("more diff lines not shown"), "{diff}");
    }

    #[test_case(MCP_SERVER ; "an_mcp_server")]
    #[test_case(BUILTIN_APP ; "a_builtin_module")]
    fn publish_refuses_a_name_the_session_uses(name: &str) {
        let taken = BTreeSet::from([MCP_SERVER.to_owned()]);
        assert!(shadow(name, &taken).is_some());
    }

    #[test]
    fn a_call_without_the_service_says_why() {
        let module = module(&[(APP, DIGEST)]);
        let error = module
            .call_plan(
                &stub_ctx(&AgentMode::Build),
                APP,
                TOOL,
                json!({}),
                String::new(),
            )
            .err()
            .unwrap();
        assert_eq!(error.message, NO_STATE);
    }

    #[test]
    fn a_tool_takes_its_input_as_one_object() {
        let mut options = call(APP, TOOL, Vec::new());
        options.kwargs.insert("text".to_owned(), json!("x"));
        assert_eq!(tool_input(APP, options).unwrap(), json!({ "text": "x" }));
        let positional = call(APP, TOOL, vec![json!({ "text": "x" })]);
        assert_eq!(tool_input(APP, positional).unwrap(), json!({ "text": "x" }));
        assert!(tool_input(APP, call(APP, TOOL, vec![json!(1)])).is_err());
    }

    #[cfg(unix)]
    mod published {
        use std::fs::Permissions;
        use std::os::unix::fs::{PermissionsExt, symlink};
        use std::path::PathBuf;
        use std::sync::Mutex;

        use caudra_apps::bindings::{Available, INTEGRATIONS_DOCS, mcp_binding};
        use caudra_apps::bundle::SKILLS_DIR;
        use caudra_apps::health::Health;
        use caudra_apps::{AppLimits, Bundle, ConnectionAnswer, ConnectionCall, ConnectionReply};
        use caudra_config::limits::LimitPart;
        use caudra_config::{Effect, PermissionRule, PermissionsConfig};
        use caudra_integrations::cutoff::Cutoff;
        use caudra_storage::apps::SessionUse;
        use caudra_storage::id::SessionId;
        use caudra_storage::project_registry::{DecidedBy, LOCAL_NODE, ProjectKind};
        use caudra_storage::secrets::save_remembered_secret;
        use caudra_storage::sessions::SessionDatabase;
        use caudra_storage::spaces::limits::ItemSet;
        use caudra_storage::spaces::{GENERAL, scoped};
        use caudra_storage::tool_ledger::ToolOutcome;
        use flume::Receiver;
        use futures_lite::future;
        use serde_json::json;
        use tempfile::{Builder, TempDir};
        use test_case::test_case;

        use super::super::*;
        use super::{APP, READ_TOOL as NOTES, SECRET, TOOL};
        use crate::cancel::CancelToken;
        use crate::code::app_tabs::AppTabHost;
        use crate::code::gateway::Gateway;
        use crate::code::js::JsRunner;
        use crate::code::runner::{
            ReplLease, ReplSlot, ScriptHost, ScriptOutput, ScriptRun, ScriptRunner,
        };
        use crate::hold::tests::pause;
        use crate::peers::NO_HUB;
        use crate::permissions::{PermissionAnswer, PermissionManager, PermissionMode};
        use crate::projects;
        use crate::secrets::SecretVaults;
        use crate::spaces::activity::tests::offered;
        use crate::spaces::tests::offered_block;
        use crate::tools::FILE_READ_TOOL_NAME;
        use crate::tools::test_support::stub_ctx_asking;
        use crate::{AgentEvent, AgentMode, Envelope, EventSender};

        const STANDUP_DRAFT: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../caudra-apps/tests/examples/standup"
        );
        const APP_FILE: &str = "app.ts";
        const UI_DIRECTORY: &str = "ui";
        const MISSING_APP: &str = "missing";
        const NOT_INSTALLED: &str = "No app `missing` is installed";
        const BUNDLED_APP: &str = "pstack/benny";
        const BUNDLED_NAME: &str = "benny";
        const OPENED_PAGES: usize = 2;
        const USED_BY_SESSION: &str =
            "the session's newest publish or checkout must name it as using the app";
        const STATE_DIRECTORY: &str = "state";
        const MCP_ROLE: &str = "tracker";
        const LINEAR: &str = "linear";
        const LIST_ISSUES: &str = "list_issues";
        const READER: &str = "reader";
        const ISSUES: &str = "issues";
        const READER_SOURCE: &str = r#"export const meta = {
  name: "reader",
  description: "Reads the issues.",
  tools: {
    issues: { description: "Lists the issues.", input: { type: "object" }, read_only: true },
  },
  uses: { mcp: { tracker: { server: "linear", tools: ["list_issues"] } } },
};

export async function issues(_input: {}, ctx: AppContext) {
  return (await ctx.mcp.tracker.call("list_issues")).text;
}
"#;
        const DRAFT_DIRECTORY: &str = "draft";
        const FRESH_SCRATCH: &str = "fresh-scratch";
        const LINKED_SCRATCH: &str = "linked-scratch";
        const DIRECTORY_MODE: u32 = 0o700;
        const NOTE: &str = "ship the release";
        const MAX_NOTES: &str = "const MAX_NOTES = 20;";
        const FEWER_NOTES: &str = "const MAX_NOTES = 19;";
        const STATUS_ORIGIN: &str = r#"http: ["https://status.example.com"]"#;
        const MORE_ORIGINS: &str =
            r#"http: ["https://status.example.com", "https://api.example.com"]"#;
        const NEW_ORIGIN_LINE: &str = "+ http https://api.example.com";
        const TRIAGE_DRAFT: &str = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../caudra-apps/tests/examples/triage"
        );
        const TRIAGE: &str = "triage";
        const ROLE: &str = "tracker";
        const JIRA: &str = "jira";
        const GITHUB: &str = "github";
        const FIRST_JIRA: &str = "jira-1";
        const SECOND_JIRA: &str = "jira-2";
        const FIRST_GITHUB: &str = "github-1";
        const ROLES: &str = r#"tracker: { service: "jira", write: ["POST"] }"#;
        const DESCRIPTION: &str = "least recently updated first";
        const ROLE_LINE: &str = "+ connection tracker";
        const NO_CHANGES: &str = "No capability changes";
        const ALICE: &str = "alice";
        const BOB: &str = "bob";
        const WATCHER: &str = "watcher";
        const BUILDER: &str = "@peer_builder";
        const WATCHER_SOURCE: &str = r#"export const meta = {
  name: "watcher",
  description: "Tells the builder when a hook fires.",
  tools: { noop: { description: "Does nothing.", input: { type: "object" }, read_only: true } },
  triggers: { pushed: { webhook: { secret: "HOOK_SECRET" } } },
  uses: { sessions: { message: ["@builder"] } },
};

export async function noop() {}

export async function on_pushed(_event: WebhookEvent, ctx: AppContext) {
  await ctx.sessions.message("@builder", "Pushed.");
}
"#;
        const FIRST_TITLE: &str = "first";
        const SECOND_TITLE: &str = "second";
        const PUSHED: &str = "Pushed.";
        const PUSHED_AGAIN: &str = "Pushed again.";
        const PUSHED_ONCE_MORE: &str = "Pushed once more.";
        const ACTOR: &str = "test";
        const OWNER: &str = "Owner";
        const GUEST: &str = "Guest";
        const TODAY: &str = "`notes/${new Date(ctx.now()).toISOString().slice(0, 10)}`";
        const ANY_DAY: &str = r#""notes""#;
        /// Stand for the app and the draft directory in the calls of a test case.
        const NAME_MARK: &str = "NAME";
        const DRAFT_MARK: &str = "DRAFT";
        const CLOSED: &str = "is not open to the agents of this space";
        const HOLDS_CLOSED: &str = "holds a folder that is not open to the agents of this space";
        const ACTIVE_FILE: &str = "apps/standup/active";

        /// Lists the connections it was given and answers every call with an empty page.
        #[derive(Default)]
        struct FakeConnections {
            available: Mutex<Vec<Available>>,
            called: Mutex<Vec<String>>,
        }

        impl Connections for FakeConnections {
            fn available(&self) -> Result<Vec<Available>, String> {
                Ok(self.available.lock().unwrap().clone())
            }

            fn call(&self, call: ConnectionCall, _cutoff: Arc<Cutoff>) -> ConnectionAnswer {
                self.called.lock().unwrap().push(call.connection);
                ConnectionAnswer {
                    reply: Ok(ConnectionReply::Data(
                        json!({ "items": [], "next_cursor": null }),
                    )),
                    hidden: Vec::new(),
                }
            }
        }

        fn connection(id: &str, service: &str) -> Available {
            Available {
                id: id.to_owned(),
                service: service.to_owned(),
                label: format!("{ALICE} on {id}.example.com"),
                identity: ALICE.to_owned(),
            }
        }

        struct Fixture {
            directory: TempDir,
            apps: Arc<Apps>,
            connections: Arc<FakeConnections>,
            ctx: ToolContext,
            permissions: Arc<PermissionManager>,
            events: Receiver<Envelope>,
        }

        impl Fixture {
            /// A state directory with nothing installed, a draft of the standup example, and
            /// a session asking under `config` in `mode`.
            fn new(config: PermissionsConfig, mode: Option<PermissionMode>) -> Self {
                Self::with_draft(config, mode, STANDUP_DRAFT, Vec::new())
            }

            /// As [`Fixture::new`], with a draft of the example in `example` and the user's
            /// connections `available`.
            fn with_draft(
                config: PermissionsConfig,
                mode: Option<PermissionMode>,
                example: &str,
                available: Vec<Available>,
            ) -> Self {
                let directory = Builder::new()
                    .permissions(Permissions::from_mode(DIRECTORY_MODE))
                    .tempdir()
                    .unwrap();
                let state = StateDir::from_path(directory.path().join(STATE_DIRECTORY));
                fs::create_dir(state.path()).unwrap();
                fs::set_permissions(state.path(), Permissions::from_mode(DIRECTORY_MODE)).unwrap();
                let database = Arc::new(Mutex::new(SessionDatabase::open_state(&state).unwrap()));
                let apps = Arc::new(Apps::new(&state, database, AppLimits::default()).unwrap());
                let draft = directory.path().join(DRAFT_DIRECTORY);
                fs::create_dir(&draft).unwrap();
                fs::copy(Path::new(example).join(APP_FILE), draft.join(APP_FILE)).unwrap();
                let permissions = Arc::new(PermissionManager::new_nonpersistent(
                    config,
                    directory.path().to_owned(),
                    Arc::default(),
                ));
                permissions.set_session_mode(mode);
                let (sender, events) = flume::unbounded();
                let ctx = stub_ctx_asking(
                    &AgentMode::Build,
                    Arc::clone(&permissions),
                    &EventSender::new(sender, 0),
                );
                Self {
                    directory,
                    apps,
                    connections: Arc::new(FakeConnections {
                        available: Mutex::new(available),
                        ..FakeConnections::default()
                    }),
                    ctx,
                    permissions,
                    events,
                }
            }

            fn yolo() -> Self {
                Self::new(PermissionsConfig::default(), Some(PermissionMode::Yolo))
            }

            /// The standup app in the first of two new spaces, holding a note, and a session in
            /// the second.
            async fn apart() -> (Self, [SpaceId; 2]) {
                let mut fixture = Self::yolo();
                let spaces = [OWNER, GUEST].map(|name| fixture.database().spaces().made(name));
                fixture.edit(TODAY, ANY_DAY);
                fixture.enter(spaces[0]);
                fixture.run(&fixture.publish()).await;
                fixture
                    .run(&format!("await {APP}.{TOOL}({{ text: {NOTE:?} }});"))
                    .await;
                fixture.enter(spaces[1]);
                (fixture, spaces)
            }

            fn database(&self) -> SessionDatabase {
                SessionDatabase::open_state(&self.state()).unwrap()
            }

            /// Moves the session to `space`.
            fn enter(&mut self, space: SpaceId) {
                self.hold_to(SpaceContext::enter(&self.state(), None, space).unwrap());
            }

            fn hold_to(&mut self, space: SpaceContext) {
                self.permissions.enter(&space);
                self.ctx.space = space;
            }

            fn share(&self, space: SpaceId, access: Option<Access>) {
                self.database()
                    .spaces()
                    .share(ItemKind::App, APP, space, access, ACTOR)
                    .unwrap();
            }

            fn state(&self) -> StateDir {
                StateDir::from_path(self.directory.path().join(STATE_DIRECTORY))
            }

            fn draft(&self) -> PathBuf {
                self.directory.path().join(DRAFT_DIRECTORY)
            }

            fn edit(&self, from: &str, to: &str) {
                let file = self.draft().join(APP_FILE);
                let source = fs::read_to_string(&file).unwrap();
                assert!(source.contains(from), "{from}");
                fs::write(&file, source.replace(from, to)).unwrap();
            }

            fn publish(&self) -> String {
                format!("return await apps.publish({:?});", self.draft().display())
            }

            /// Publishes an app that calls a tool of an MCP server.
            fn publish_reader(&self) {
                let answer = json!({"content": []});
                let pool = Arc::new(mcp::stub_pool(LINEAR, &[(LIST_ISSUES, true)], answer));
                mcp::install(&self.state(), Arc::clone(&pool));
                let space = &self.ctx.space;
                let deadline = Instant::now() + DISCOVERY_TIMEOUT;
                let server = pool.server(space, LINEAR, deadline, &CancelToken::none());
                let role = McpRole {
                    name: MCP_ROLE.to_owned(),
                    server: Some(LINEAR.to_owned()),
                    tools: vec![LIST_ISSUES.to_owned()],
                };
                let binding = mcp_binding(&role, &server.unwrap().unwrap(), "").unwrap();
                let source = READER_SOURCE.as_bytes().to_vec();
                let bundle = Bundle::new(vec![(APP_FILE.to_owned(), source)]).unwrap();
                self.apps
                    .publish_over(space.held().space(), &bundle, None, &[binding], &[])
                    .unwrap();
            }

            /// Publishes with `options`, answering a refusal as its message.
            fn publish_with(&self, options: &str) -> String {
                format!(
                    "try {{ return await apps.publish({:?}, {options}); }} catch (error) {{ return String(error); }}",
                    self.draft().display()
                )
            }

            fn bound(&self) -> String {
                self.apps.bindings(TRIAGE).unwrap()[0].connection.clone()
            }

            /// An `apps` module over what is installed now, as a run starting now sees it.
            fn module(&self) -> AppsModule {
                AppsModule::over(
                    Some(self.state()),
                    Ok(Arc::clone(&self.apps)),
                    Some(Arc::clone(&self.connections) as Arc<dyn Connections>),
                    None,
                    seen(&self.apps, &self.ctx.space).unwrap(),
                    BTreeSet::new(),
                )
            }

            async fn run(&self, code: &str) -> ScriptOutput {
                self.run_on(self.module(), code).await
            }

            /// Makes `call` in the run of `module`, answering a refusal as its message.
            async fn attempt(&self, module: AppsModule, call: &str) -> Value {
                let call = call.replace(DRAFT_MARK, &self.draft().to_string_lossy());
                let code = format!(
                    "try {{ return await {call}; }} catch (error) {{ return (error as Error).message; }}"
                );
                self.run_on(module, &code).await.result
            }

            async fn run_on(&self, module: AppsModule, code: &str) -> ScriptOutput {
                let host: Arc<dyn ScriptHost> =
                    Arc::new(Gateway::new(self.ctx.clone(), vec![Arc::new(module)]));
                JsRunner::default()
                    .run(ScriptRun {
                        code: code.to_owned(),
                        host,
                        state: ReplLease::acquire(&ReplSlot::shared(false)).await,
                        cancel: CancelToken::none(),
                        reset: false,
                        timeout: None,
                        record: None,
                    })
                    .await
                    .output
                    .unwrap()
            }

            /// Runs `code`, allowing once each prompt it raises, and returns what each prompt
            /// said.
            async fn answering(&self, code: &str) -> (ScriptOutput, Vec<String>) {
                let mut asked = Vec::new();
                let answering = async {
                    loop {
                        let envelope = self.events.recv_async().await.unwrap();
                        if let AgentEvent::PermissionRequest(request) = envelope.event {
                            assert!(
                                self.permissions
                                    .answer(&request.id, PermissionAnswer::AllowOnce)
                            );
                            asked.push(request.presentation.action.clone());
                        }
                    }
                };
                let output = future::or(self.run(code), answering).await;
                (output, asked)
            }
        }

        #[test]
        fn a_published_app_is_called_and_logged() {
            smol::block_on(async {
                let fixture = Fixture::yolo();
                let published = fixture
                    .run(&format!(
                        "return await apps.publish({:?}, {{ expected: null }});",
                        fixture.draft().display()
                    ))
                    .await;
                assert_eq!(published.result[NAME_PARAM], APP, "{published:?}");
                let revision = published.result[REVISION_PARAM].clone();

                let called = fixture
                    .run(&format!(
                        "const added = await {APP}.{TOOL}({{ text: {NOTE:?} }}); return {{ added, logs: await apps.logs({APP:?}) }};"
                    ))
                    .await;
                assert_eq!(called.result["added"], json!({ "count": 1 }), "{called:?}");
                let logs = called.result["logs"].as_array().unwrap();
                assert_eq!(logs.len(), 1, "{called:?}");
                assert_eq!(logs[0][TOOL_PARAM], TOOL);
                assert_eq!(logs[0][REVISION_PARAM], revision);
            });
        }

        #[test]
        fn an_app_published_in_the_same_snippet_opens_in_the_session_front_ends() {
            smol::block_on(async {
                let mut fixture = Fixture::yolo();
                let ui = fixture.draft().join(UI_DIRECTORY);
                fs::create_dir(&ui).unwrap();
                for entry in fs::read_dir(Path::new(STANDUP_DRAFT).join(UI_DIRECTORY)).unwrap() {
                    let entry = entry.unwrap();
                    fs::copy(entry.path(), ui.join(entry.file_name())).unwrap();
                }
                let session = SessionId::generate();
                fixture.ctx.session_id = Some(SessionRef::from_id(session));
                let _front_end = AppTabHost::new(session, |_| OPENED_PAGES);
                let opened = fixture
                    .run(&format!(
                        "const {{ name }} = await apps.publish({:?}); return await apps.open(name);",
                        fixture.draft().display()
                    ))
                    .await;
                assert_eq!(opened.result["opened"], OPENED_PAGES, "{opened:?}");
            });
        }

        #[test]
        fn apps_list_reads_health_in_the_state_directory_the_module_opened() {
            smol::block_on(async {
                let fixture = Fixture::yolo();
                fixture.publish_reader();

                let listed = fixture.run("return await apps.list();").await;

                assert_eq!(
                    listed.result[0][HEALTH_FIELD],
                    json!(Health::Ok),
                    "{listed:?}"
                );
            });
        }

        #[test]
        fn the_session_that_last_published_or_checked_out_an_app_uses_it() {
            smol::block_on(async {
                let mut fixture = Fixture::yolo();
                let session = SessionId::generate();
                fixture.ctx.session_id = Some(SessionRef::from_id(session));
                let users = |fixture: &Fixture| -> Vec<(String, SessionUse)> {
                    fixture
                        .apps
                        .session_users(APP, MAX_RUNS_PAGE)
                        .unwrap()
                        .into_iter()
                        .map(|user| (user.session, user.via))
                        .collect()
                };

                let published = fixture.run(&fixture.publish()).await;
                assert_eq!(published.result[NAME_PARAM], APP, "{published:?}");
                assert_eq!(
                    users(&fixture),
                    [(session.to_string(), SessionUse::Publish)],
                    "{USED_BY_SESSION}"
                );

                let checked_out = fixture
                    .run(&format!("return await apps.checkout({APP:?});"))
                    .await;
                assert!(checked_out.result[DIR_PARAM].is_string(), "{checked_out:?}");
                assert_eq!(
                    users(&fixture),
                    [(session.to_string(), SessionUse::Checkout)],
                    "{USED_BY_SESSION}"
                );
            });
        }

        #[test_case(APP, NO_UI ; "an_app_without_a_ui")]
        #[test_case(MISSING_APP, NOT_INSTALLED ; "an_app_not_installed")]
        fn open_refuses(name: &str, refusal: &str) {
            smol::block_on(async {
                let fixture = Fixture::yolo();
                fixture.run(&fixture.publish()).await;
                let refused = fixture
                    .run(&format!(
                        "try {{ return await apps.open({name:?}); }} catch (error) {{ return String(error); }}"
                    ))
                    .await;
                let message = refused.result.as_str().unwrap_or_default();
                assert!(message.contains(refusal), "{refused:?}");
            });
        }

        #[test]
        fn checkouts_go_only_in_a_directory_of_their_own_under_scratch() {
            let fixture = Fixture::yolo();
            let (fresh, linked) = (
                fixture.directory.path().join(FRESH_SCRATCH),
                fixture.directory.path().join(LINKED_SCRATCH),
            );
            fs::create_dir(&linked).unwrap();
            symlink(fixture.draft(), linked.join(CHECKOUTS_DIR)).unwrap();

            let made = checkouts_root(&fresh);
            let refused = checkouts_root(&linked);

            assert_eq!(made, Ok(fresh.join(CHECKOUTS_DIR)));
            assert!(fresh.join(CHECKOUTS_DIR).is_dir());
            assert!(
                refused
                    .as_ref()
                    .is_err_and(|error| error.ends_with(NOT_A_CHECKOUT_DIR)),
                "{refused:?}"
            );
        }

        #[test]
        fn a_bundled_app_checks_out_as_a_draft_and_names_the_installed_revision() {
            smol::block_on(async {
                let fixture = Fixture::yolo();
                let root = fixture.directory.path().join(CHECKOUTS_DIR);
                fs::create_dir(&root).unwrap();
                let check_out =
                    || check_out_bundled(&fixture.apps, &fixture.ctx.space, BUNDLED_APP, &root);
                let first = check_out().unwrap();
                assert_eq!(first[REVISION_PARAM], Value::Null);
                let dir = first[DIR_PARAM].as_str().unwrap().to_owned();
                let published = fixture
                    .run(&format!(
                        "return await apps.publish({dir:?}, {{ expected: null }});"
                    ))
                    .await;
                assert_eq!(published.result[NAME_PARAM], BUNDLED_NAME, "{published:?}");

                let second = check_out().unwrap();
                assert_eq!(second[REVISION_PARAM], published.result[REVISION_PARAM]);
                assert_ne!(second[DIR_PARAM], first[DIR_PARAM]);
            });
        }

        #[test_case("pstack/nope" ; "an_app_pstack_does_not_ship")]
        #[test_case("mattpocock/benny" ; "a_pack_with_no_apps")]
        fn a_bundled_checkout_of_nothing_names_the_bundled_apps(source: &str) {
            let fixture = Fixture::yolo();
            let space = &fixture.ctx.space;
            let error = check_out_bundled(&fixture.apps, space, source, fixture.directory.path())
                .unwrap_err()
                .message;
            assert!(error.contains(NO_BUNDLED_APP), "{error}");
            assert!(error.contains(BUNDLED_APP), "{error}");
        }

        #[test]
        fn a_bundled_checkout_names_no_hidden_revision() {
            smol::block_on(async {
                let (mut fixture, [owner, _]) = Fixture::apart().await;
                let root = fixture.directory.path().join(CHECKOUTS_DIR);
                fs::create_dir(&root).unwrap();
                let check_out = |fixture: &Fixture| {
                    check_out_bundled(&fixture.apps, &fixture.ctx.space, BUNDLED_APP, &root)
                        .unwrap()
                };
                let published = fixture
                    .run(&format!(
                        "return await apps.publish({:?});",
                        check_out(&fixture)[DIR_PARAM].as_str().unwrap()
                    ))
                    .await;
                assert_eq!(published.result[NAME_PARAM], BUNDLED_NAME, "{published:?}");
                assert_ne!(check_out(&fixture)[REVISION_PARAM], Value::Null);

                fixture.enter(owner);
                assert_eq!(check_out(&fixture)[REVISION_PARAM], Value::Null);
            });
        }

        #[test_case(r#"apps.call("NAME", "notes")"# ; "call")]
        #[test_case(r#"apps.logs("NAME")"# ; "logs")]
        #[test_case(r#"apps.checkout("NAME")"# ; "checkout")]
        #[test_case(r#"apps.open("NAME")"# ; "open")]
        #[test_case(r#"apps.rollback("NAME", "0")"# ; "rollback")]
        #[test_case(r#"apps.bind("NAME", "tracker", "jira-1")"# ; "bind")]
        fn hidden_and_missing_apps_answer_alike(call: &str) {
            smol::block_on(async {
                let (fixture, _) = Fixture::apart().await;
                let [hidden, missing] =
                    [APP, MISSING_APP].map(|name| call.replace(NAME_MARK, name));
                let missing = fixture
                    .attempt(fixture.module(), &missing)
                    .await
                    .to_string();
                assert!(missing.contains(NOT_INSTALLED), "{missing}");
                let hidden = fixture.attempt(fixture.module(), &hidden).await.to_string();
                assert_eq!(hidden, missing.replace(MISSING_APP, APP));
            });
        }

        #[test_case(r#"apps.publish("DRAFT")"# ; "over_whatever_is_active")]
        #[test_case(r#"apps.publish("DRAFT", { expected: null })"# ; "as_a_new_app")]
        #[test_case(r#"apps.publish("DRAFT", { expected: "0" })"# ; "over_a_guessed_revision")]
        fn publishing_a_hidden_name_says_only_taken(call: &str) {
            smol::block_on(async {
                let (fixture, _) = Fixture::apart().await;
                let refused = fixture.attempt(fixture.module(), call).await;
                let taken = AppError::NameTaken(APP.to_owned()).to_string();
                assert_eq!(refused, json!(taken));
            });
        }

        #[test]
        fn a_trial_named_like_a_hidden_app_starts_empty() {
            smol::block_on(async {
                let (mut fixture, [owner, _]) = Fixture::apart().await;
                let trial = format!(
                    "return (await apps.try({:?}, {NOTES:?})).result;",
                    fixture.draft().display()
                );
                assert_eq!(fixture.run(&trial).await.result, json!([]));

                fixture.enter(owner);
                assert_eq!(fixture.run(&trial).await.result[0]["text"], NOTE);
            });
        }

        #[test_case(Access::Use, r#"apps.publish("DRAFT")"# ; "a_use_share_publishing")]
        #[test_case(Access::Use, r#"apps.rollback("standup", "0")"# ; "a_use_share_rolling_back")]
        #[test_case(Access::Use, r#"apps.bind("standup", "tracker", "jira-1")"# ; "a_use_share_binding")]
        #[test_case(Access::Read, "standup.notes({})" ; "a_read_share_calling")]
        #[test_case(Access::Read, r#"apps.open("standup")"# ; "a_read_share_opening")]
        fn a_share_refuses_more_than_it_allows(access: Access, call: &str) {
            smol::block_on(async {
                let (fixture, [_, guest]) = Fixture::apart().await;
                fixture.share(guest, Some(access));
                let refused = fixture.attempt(fixture.module(), call).await;
                assert_eq!(refused, json!(too_little_access(APP).message));
            });
        }

        #[test_case(Access::Use, "standup.notes({})" ; "calling")]
        #[test_case(Access::Read, r#"apps.logs("standup")"# ; "reading_the_logs")]
        fn unsharing_stops_the_next_call(access: Access, call: &str) {
            smol::block_on(async {
                let (fixture, [_, guest]) = Fixture::apart().await;
                fixture.share(guest, Some(access));
                let (shared, started) = (fixture.module(), fixture.module());
                let answered = fixture.attempt(shared, call).await;
                assert!(answered.is_array(), "{answered}");

                fixture.share(guest, None);
                let refused = fixture.attempt(started, call).await;
                assert_eq!(refused, json!(not_installed(APP).message));
            });
        }

        #[test_case("standup.notes({})" ; "calling")]
        #[test_case(r#"apps.try("DRAFT", "notes")"# ; "trying")]
        fn a_call_approved_after_the_app_was_unshared_is_refused(call: &str) {
            smol::block_on(async {
                let (fixture, [_, guest]) = Fixture::apart().await;
                fixture.share(guest, Some(Access::Use));
                fixture.permissions.set_session_mode(None);
                let approving = async {
                    loop {
                        let envelope = fixture.events.recv_async().await.unwrap();
                        if let AgentEvent::PermissionRequest(request) = envelope.event {
                            fixture.share(guest, None);
                            assert!(
                                fixture
                                    .permissions
                                    .answer(&request.id, PermissionAnswer::AllowOnce)
                            );
                        }
                    }
                };
                let refused = future::or(fixture.attempt(fixture.module(), call), approving).await;
                assert_eq!(refused, json!(not_installed(APP).message));
            });
        }

        #[test]
        fn an_app_looks_secrets_up_in_its_own_space() {
            smol::block_on(async {
                let (mut fixture, [owner, guest]) = Fixture::apart().await;
                let state = fixture.state();
                for (space, value) in [(owner, OWNER), (guest, GUEST)] {
                    save_remembered_secret(&state, &scoped(space, SECRET), value).unwrap();
                }
                let session = SecretVaults::for_session(&state, SessionId::generate());
                fixture.ctx.secrets = Some(session);

                let borrowed = app_secrets(&fixture.ctx, APP).unwrap();
                assert!(borrowed.session.is_none());
                assert_eq!(borrowed.shell_env.config.set[SECRET], OWNER);

                fixture.enter(owner);
                let own = app_secrets(&fixture.ctx, APP).unwrap();
                assert!(own.session.is_some());
                assert_eq!(own.shell_env.config.set[SECRET], OWNER);
            });
        }

        #[test]
        fn a_call_is_held_to_the_space_the_app_belongs_to() {
            smol::block_on(async {
                let (fixture, [owner, guest]) = Fixture::apart().await;
                fixture.share(guest, Some(Access::Use));
                pause(&fixture.state(), owner, true);
                let paused = SpaceContext::enter(&fixture.state(), None, owner)
                    .unwrap()
                    .check_running()
                    .unwrap_err();
                let gateway = Gateway::new(fixture.ctx.clone(), vec![Arc::new(fixture.module())]);
                let call = gateway.javascript_call(Some(APP), NOTES, vec![json!({})]);
                let refused = gateway.call(call).reply().await.unwrap_err();
                assert_eq!(refused.message, paused.to_string());
                let rows = gateway.finish();
                assert_eq!(rows[0].refusal.as_deref(), Some(&paused));
            });
        }

        #[test]
        fn a_prompt_names_what_a_limit_would_block() {
            smol::block_on(async {
                let mut fixture = Fixture::new(PermissionsConfig::default(), None);
                fixture.enter(GENERAL);
                fixture.publish_reader();
                let call = async || {
                    let call = format!("{READER}.{ISSUES}({{}})");
                    let refused = fixture.attempt(fixture.module(), &call).await;
                    refused.as_str().unwrap().to_owned()
                };

                let (state, events) = (fixture.state(), &fixture.events);
                let offered = offered_block(&state, &fixture.permissions, events, call).await;

                assert_eq!(offered, format!("{APPS_MODULE}:{READER}.{ISSUES}"));
            });
        }

        /// The gateway's test of this name covers every other kind of call.
        #[test]
        fn an_offered_list_lets_the_same_calls_run_again() {
            smol::block_on(async {
                let (mut fixture, [owner, _]) = Fixture::apart().await;
                fixture.enter(owner);
                fixture.publish_reader();
                let call_each_way = || async {
                    let gateway =
                        Gateway::new(fixture.ctx.clone(), vec![Arc::new(fixture.module())]);
                    let named = vec![json!(APP), json!(NOTES)];
                    for call in [
                        gateway.javascript_call(Some(APP), NOTES, vec![json!({})]),
                        gateway.javascript_call(Some(APPS_MODULE), CALL, named),
                        gateway.javascript_call(Some(READER), ISSUES, vec![json!({})]),
                    ] {
                        gateway.call(call).reply().await.unwrap();
                    }
                    let rows = gateway.finish();
                    rows.iter().map(CodeCall::ledger_name).collect::<Vec<_>>()
                };
                let filed = call_each_way().await;
                assert!(filed.iter().all(|(_, source)| source == "code:apps"));
                let tools = offered(&fixture.state(), owner, |session| {
                    for (tool, source) in &filed {
                        session.add_tool_usage(tool, source, ToolOutcome::Ok, 1, 1);
                    }
                });
                fixture.database().spaces().changed(owner, |space| {
                    space.limits.tools = Some(ItemSet::Only(tools));
                });

                assert_eq!(call_each_way().await, filed);
                let unused = format!("{APP}.{TOOL}({{ text: {NOTE:?} }})");
                let refused = fixture.attempt(fixture.module(), &unused).await;
                let unused = format!("{APPS_MODULE}:{APP}.{TOOL}");
                let refusal = fixture.ctx.space.check(LimitPart::Tool, &unused);
                assert_eq!(refused, json!(refusal.unwrap_err().to_string()));
            });
        }

        #[test]
        fn an_unreadable_hidden_app_fails_nobody_else() {
            smol::block_on(async {
                let (mut fixture, [owner, _]) = Fixture::apart().await;
                fs::write(fixture.state().path().join(ACTIVE_FILE), APP).unwrap();
                assert_eq!(
                    seen(&fixture.apps, &fixture.ctx.space).map(|apps| apps.len()),
                    Ok(0)
                );

                fixture.enter(owner);
                assert!(seen(&fixture.apps, &fixture.ctx.space).is_err());
            });
        }

        #[test_case(r#"apps.validate("DRAFT")"# ; "validate")]
        #[test_case(r#"apps.test("DRAFT")"# ; "test")]
        #[test_case(r#"apps.try("DRAFT", "notes")"# ; "try_one")]
        #[test_case(r#"apps.publish("DRAFT")"# ; "publish")]
        fn a_draft_in_a_closed_directory_is_not_read(call: &str) {
            smol::block_on(async {
                let (fixture, _) = Fixture::apart().await;
                let closed = fixture.state().path().join(DRAFT_DIRECTORY);
                let call = call.replace(DRAFT_MARK, &closed.to_string_lossy());
                let missing = fixture.attempt(fixture.module(), &call).await;
                fs::rename(fixture.draft(), &closed).unwrap();
                let refused = fixture.attempt(fixture.module(), &call).await;
                assert!(refused.to_string().contains(CLOSED), "{refused}");
                assert_eq!(refused, missing);
            });
        }

        #[test]
        fn a_draft_that_holds_a_closed_directory_is_not_read() {
            smol::block_on(async {
                let (mut fixture, [owner, guest]) = Fixture::apart().await;
                fixture.enter(owner);
                let theirs = fixture.draft().join(SKILLS_DIR);
                fs::create_dir(&theirs).unwrap();
                let (state, database) = (fixture.state(), fixture.database());
                let registry = database.project_registry();
                let project = registry.create(GUEST, ProjectKind::Folder, LOCAL_NODE, false);
                let project = project.unwrap().id;
                registry.place(project, owner).unwrap();
                projects::bind(&state, &theirs, project, DecidedBy::Operator).unwrap();
                let validate = r#"apps.validate("DRAFT")"#;
                let open = fixture.attempt(fixture.module(), validate).await;
                assert_eq!(open["ok"], true, "{open}");

                let item = project.to_string();
                (database.spaces())
                    .set_home(ItemKind::Project, &item, guest, ACTOR)
                    .unwrap();
                let refused = fixture.attempt(fixture.module(), validate).await;
                assert!(refused.to_string().contains(HOLDS_CLOSED), "{refused}");
            });
        }

        #[test]
        fn a_draft_kept_from_the_file_tools_is_not_read() {
            smol::block_on(async {
                let mut fixture = Fixture::yolo();
                let scope = format!("{}*", fixture.draft().display());
                let limits =
                    json!({ "blocked": [{ "tool": FILE_READ_TOOL_NAME, "scope": scope }] });
                let limits = serde_json::from_value(limits).unwrap();
                fixture.hold_to(fixture.ctx.space.with_limits(GUEST, limits).unwrap());
                let refused = fixture
                    .attempt(fixture.module(), r#"apps.validate("DRAFT")"#)
                    .await;
                assert!(
                    refused.to_string().contains(FILE_READ_TOOL_NAME),
                    "{refused}"
                );
            });
        }

        #[test]
        fn a_wider_publish_prompt_shows_what_it_gains() {
            smol::block_on(async {
                let fixture = Fixture::new(PermissionsConfig::default(), None);
                let (first, asked) = fixture.answering(&fixture.publish()).await;
                assert_eq!(first.result[NAME_PARAM], APP, "{first:?}");
                assert_eq!(asked.len(), 1, "{asked:?}");

                fixture.edit(STATUS_ORIGIN, MORE_ORIGINS);
                let (wider, asked) = fixture.answering(&fixture.publish()).await;
                assert_eq!(wider.result[NAME_PARAM], APP, "{wider:?}");
                assert_eq!(asked.len(), 1, "{asked:?}");
                assert!(asked[0].contains(NEW_ORIGIN_LINE), "{}", asked[0]);
                assert!(
                    asked[0].contains(&format!("+++ {DRAFT_SOURCE}")),
                    "{}",
                    asked[0]
                );
                assert!(
                    asked[0].contains(&format!("+  uses: {{ {MORE_ORIGINS} }},")),
                    "{}",
                    asked[0]
                );
            });
        }

        #[test]
        fn a_call_on_a_revision_published_over_since_the_run_started_is_refused() {
            smol::block_on(async {
                let fixture = Fixture::yolo();
                fixture.run(&fixture.publish()).await;
                let started = fixture.module();
                fixture.edit(MAX_NOTES, FEWER_NOTES);
                fixture.run(&fixture.publish()).await;

                let called = fixture
                    .run_on(
                        started,
                        &format!(
                            "try {{ return await {APP}.{TOOL}({{ text: {NOTE:?} }}); }} catch (error) {{ return String(error); }}"
                        ),
                    )
                    .await;
                let refusal = called.result.as_str().unwrap_or_default();
                assert!(refusal.contains(GONE), "{called:?}");
                assert!(
                    fixture
                        .apps
                        .runs(APP, None, MAX_RUNS_PAGE)
                        .unwrap()
                        .is_empty()
                );
            });
        }
        #[test]
        fn a_role_is_bound_to_the_only_connection_of_its_service_and_reached_through_it() {
            smol::block_on(async {
                let fixture = Fixture::with_draft(
                    PermissionsConfig::default(),
                    Some(PermissionMode::Yolo),
                    TRIAGE_DRAFT,
                    vec![
                        connection(FIRST_JIRA, JIRA),
                        connection(FIRST_GITHUB, GITHUB),
                    ],
                );
                let published = fixture.run(&fixture.publish()).await;
                assert_eq!(
                    published.result[CONNECTIONS_PARAM][ROLE][CONNECTION_PARAM], FIRST_JIRA,
                    "{published:?}"
                );
                let listed = fixture.run(&format!("return await {TRIAGE}.mine();")).await;
                assert_eq!(listed.result, json!([]), "{listed:?}");
                assert_eq!(*fixture.connections.called.lock().unwrap(), [FIRST_JIRA]);
            });
        }

        #[test]
        fn several_connections_of_a_service_need_a_choice() {
            smol::block_on(async {
                let fixture = Fixture::with_draft(
                    PermissionsConfig::default(),
                    Some(PermissionMode::Yolo),
                    TRIAGE_DRAFT,
                    vec![connection(FIRST_JIRA, JIRA), connection(SECOND_JIRA, JIRA)],
                );
                let refused = fixture.run(&fixture.publish_with("{}")).await;
                let refusal = refused.result.as_str().unwrap_or_default();
                assert!(
                    refusal.contains(FIRST_JIRA) && refusal.contains(SECOND_JIRA),
                    "{refused:?}"
                );
                assert!(fixture.apps.active(TRIAGE).unwrap().is_none());
                let chosen =
                    fixture
                        .run(&fixture.publish_with(&format!(
                            "{{ connections: {{ {ROLE}: {SECOND_JIRA:?} }} }}"
                        )))
                        .await;
                assert_eq!(chosen.result[NAME_PARAM], TRIAGE, "{chosen:?}");
                assert_eq!(fixture.bound(), SECOND_JIRA);
            });
        }

        #[test]
        fn a_role_without_a_connection_of_its_service_points_to_the_integrations_page() {
            smol::block_on(async {
                let fixture = Fixture::with_draft(
                    PermissionsConfig::default(),
                    Some(PermissionMode::Yolo),
                    TRIAGE_DRAFT,
                    vec![connection(FIRST_GITHUB, GITHUB)],
                );
                let refused = fixture.run(&fixture.publish_with("{}")).await;
                let refusal = refused.result.as_str().unwrap_or_default();
                assert!(refusal.contains(INTEGRATIONS_DOCS), "{refused:?}");
                assert!(fixture.apps.active(TRIAGE).unwrap().is_none());
            });
        }

        #[test_case(r#"write: ["POST"]"#, r#"write: ["POST", "PUT"]"# ; "a_new_write_method")]
        #[test_case(r#"service: "jira""#, r#"service: "github""# ; "a_changed_service")]
        #[test_case(ROLES, r#"tracker: { service: "jira", write: ["POST"] }, code: "github""# ; "a_new_role")]
        fn a_wider_grant_prompt_shows_the_new_connection(from: &str, to: &str) {
            smol::block_on(async {
                let fixture = Fixture::with_draft(
                    PermissionsConfig::default(),
                    None,
                    TRIAGE_DRAFT,
                    vec![
                        connection(FIRST_JIRA, JIRA),
                        connection(FIRST_GITHUB, GITHUB),
                    ],
                );
                let (first, asked) = fixture.answering(&fixture.publish()).await;
                assert_eq!(first.result[NAME_PARAM], TRIAGE, "{first:?}");
                assert!(asked[0].contains(ROLE_LINE), "{}", asked[0]);

                fixture.edit(from, to);
                let (wider, asked) = fixture.answering(&fixture.publish()).await;
                assert_eq!(wider.result[NAME_PARAM], TRIAGE, "{wider:?}");
                assert_eq!(asked.len(), 1, "{asked:?}");
                assert!(asked[0].contains("+ connection"), "{}", asked[0]);
                assert!(!asked[0].contains(NO_CHANGES), "{}", asked[0]);
            });
        }

        #[derive(Debug, Clone, Copy)]
        enum Widening {
            Publish,
            Rollback,
            Bind,
        }

        #[derive(Debug, PartialEq)]
        enum Settled {
            Prompts,
            Silently,
            Refused,
        }

        /// Readies a call that activates more reach than the app has under YOLO, and returns
        /// the snippet that makes it, answering a refusal as its message.
        async fn widening(fixture: &Fixture, operation: Widening) -> String {
            let narrow = r#"write: ["POST"]"#;
            let wide = r#"write: ["POST", "PUT"]"#;
            let first_jira = format!("{{ connections: {{ {ROLE}: {FIRST_JIRA:?} }} }}");
            let call = match operation {
                Widening::Publish => {
                    fixture.run(&fixture.publish_with(&first_jira)).await;
                    fixture.edit(narrow, wide);
                    format!(
                        "apps.publish({:?}, {first_jira})",
                        fixture.draft().display()
                    )
                }
                Widening::Rollback => {
                    fixture.edit(narrow, wide);
                    let wider = fixture.run(&fixture.publish_with(&first_jira)).await;
                    fixture.edit(wide, narrow);
                    fixture.run(&fixture.publish_with(&first_jira)).await;
                    format!(
                        "apps.rollback({TRIAGE:?}, {})",
                        wider.result[REVISION_PARAM]
                    )
                }
                Widening::Bind => {
                    fixture.run(&fixture.publish_with(&first_jira)).await;
                    format!("apps.bind({TRIAGE:?}, {ROLE:?}, {SECOND_JIRA:?})")
                }
            };
            format!("try {{ return await {call}; }} catch (error) {{ return String(error); }}")
        }

        /// A publish, rollback or bind that reaches more follows the permission rules as any
        /// other write: YOLO and an allow rule naming the app settle it, a deny refuses it, and
        /// otherwise it asks.
        #[test_case(Widening::Publish, None, None, Settled::Prompts ; "a_publish_asks")]
        #[test_case(Widening::Publish, Some(Effect::Allow), None, Settled::Silently ; "an_allow_settles_a_publish")]
        #[test_case(Widening::Publish, Some(Effect::Deny), None, Settled::Refused ; "a_deny_refuses_a_publish")]
        #[test_case(Widening::Publish, None, Some(PermissionMode::Yolo), Settled::Silently ; "yolo_settles_a_publish")]
        #[test_case(Widening::Rollback, None, None, Settled::Prompts ; "a_rollback_asks")]
        #[test_case(Widening::Rollback, Some(Effect::Allow), None, Settled::Silently ; "an_allow_settles_a_rollback")]
        #[test_case(Widening::Rollback, Some(Effect::Deny), None, Settled::Refused ; "a_deny_refuses_a_rollback")]
        #[test_case(Widening::Rollback, None, Some(PermissionMode::Yolo), Settled::Silently ; "yolo_settles_a_rollback")]
        #[test_case(Widening::Bind, None, None, Settled::Prompts ; "a_bind_asks")]
        #[test_case(Widening::Bind, Some(Effect::Allow), None, Settled::Silently ; "an_allow_settles_a_bind")]
        #[test_case(Widening::Bind, Some(Effect::Deny), None, Settled::Refused ; "a_deny_refuses_a_bind")]
        #[test_case(Widening::Bind, None, Some(PermissionMode::Yolo), Settled::Silently ; "yolo_settles_a_bind")]
        fn a_widening_change_follows_the_permission_rules(
            operation: Widening,
            rule: Option<Effect>,
            mode: Option<PermissionMode>,
            expected: Settled,
        ) {
            smol::block_on(async {
                let fixture = Fixture::with_draft(
                    PermissionsConfig::default(),
                    Some(PermissionMode::Yolo),
                    TRIAGE_DRAFT,
                    vec![connection(FIRST_JIRA, JIRA), connection(SECOND_JIRA, JIRA)],
                );
                let code = widening(&fixture, operation).await;
                fixture.permissions.set_session_mode(mode);
                fixture.permissions.set_project_with_config(
                    fixture.directory.path(),
                    PermissionsConfig {
                        rules: rule
                            .into_iter()
                            .map(|effect| PermissionRule {
                                tool: ToolKey::native(CODE_TOOL_NAME),
                                scope: Some(TRIAGE.to_owned()),
                                effect,
                            })
                            .collect(),
                        ..PermissionsConfig::default()
                    },
                );

                let (output, asked) = fixture.answering(&code).await;

                let settled = match (output.result.is_object(), asked.len()) {
                    (true, 0) => Settled::Silently,
                    (true, 1) => Settled::Prompts,
                    (false, 0) => Settled::Refused,
                    _ => panic!("{output:?} {asked:?}"),
                };
                assert_eq!(settled, expected, "{output:?}");
            });
        }

        #[test]
        fn a_connection_that_now_signs_in_as_another_user_is_bound_as_that_user() {
            smol::block_on(async {
                let fixture = Fixture::with_draft(
                    PermissionsConfig::default(),
                    None,
                    TRIAGE_DRAFT,
                    vec![connection(FIRST_JIRA, JIRA)],
                );
                let (first, _) = fixture.answering(&fixture.publish()).await;
                assert_eq!(first.result[NAME_PARAM], TRIAGE, "{first:?}");
                fixture.connections.available.lock().unwrap()[0].identity = BOB.to_owned();

                fixture.edit(DESCRIPTION, "oldest first");
                let (again, asked) = fixture.answering(&fixture.publish()).await;

                assert_eq!(again.result[NAME_PARAM], TRIAGE, "{again:?}");
                assert_eq!(asked.len(), 1, "{asked:?}");
                assert_eq!(fixture.apps.bindings(TRIAGE).unwrap()[0].identity, BOB);
            });
        }

        fn holder(title: &str) -> Holder {
            Holder {
                name: BUILDER.to_owned(),
                session: SessionId::generate().to_string(),
                title: title.to_owned(),
            }
        }

        /// A fixture whose draft is the watcher, which messages `@builder`.
        fn watcher() -> Fixture {
            let fixture = Fixture::yolo();
            fs::write(fixture.draft().join(APP_FILE), WATCHER_SOURCE).unwrap();
            fixture
        }

        /// Stages the draft as a publish of it would, with `holders` holding messaging names.
        fn staged(fixture: &Fixture, holders: Result<&[Holder], &str>) -> Result<Staged, String> {
            let bindable = Bindable {
                space: &fixture.ctx.space,
                connections: None,
                holders,
                chosen: &BTreeMap::new(),
                mcp: None,
                chosen_mcp: &BTreeMap::new(),
                cancel: &CancelToken::none(),
            };
            stage(
                Arc::clone(&fixture.apps),
                &bindable,
                &fixture.draft(),
                &BTreeSet::new(),
                Expected::Active,
            )
            .map_err(|error| error.message)
        }

        fn publish_staged(fixture: &Fixture, staged: Staged) {
            fixture
                .apps
                .publish(
                    &staged.bundle,
                    staged.previous.as_deref(),
                    &staged.change.bindings,
                )
                .unwrap();
        }

        fn bound_session(fixture: &Fixture) -> String {
            fixture
                .apps
                .bindings(WATCHER)
                .unwrap()
                .into_iter()
                .find(|binding| binding.role == BUILDER)
                .unwrap()
                .connection
        }

        #[test]
        fn a_messaging_name_no_session_holds_is_refused_at_publish() {
            let fixture = watcher();

            let refused = staged(&fixture, Ok(&[])).err();

            assert_eq!(
                refused,
                Some(BindingError::NoSession(BUILDER.to_owned()).to_string())
            );
        }

        #[test_case(false; "a_draft_messaging_no_session")]
        #[test_case(true; "a_draft_messaging_a_session_by_name")]
        fn messaging_names_that_did_not_read_refuse_only_a_draft_that_messages_by_name(
            messages: bool,
        ) {
            let fixture = if messages { watcher() } else { Fixture::yolo() };

            let refused = staged(&fixture, Err(NO_HUB)).err();

            assert_eq!(refused.as_deref(), messages.then_some(NO_HUB));
        }

        #[test]
        fn a_messaging_name_binds_to_the_session_holding_it_and_moves_only_by_asking() {
            let fixture = watcher();
            let (first, second) = (holder(FIRST_TITLE), holder(SECOND_TITLE));

            let opened = staged(&fixture, Ok(std::slice::from_ref(&first))).unwrap();
            assert!(opened.change.widens);
            assert!(
                opened.change.context.contains(&format!(
                    "+ session {BUILDER} -> {FIRST_TITLE:?} ({})",
                    first.session
                )),
                "{}",
                opened.change.context
            );
            publish_staged(&fixture, opened);
            assert_eq!(bound_session(&fixture), first.session);

            fixture.edit(PUSHED, PUSHED_AGAIN);
            let kept = staged(&fixture, Ok(&[])).unwrap();
            assert!(!kept.change.widens, "{}", kept.change.context);
            publish_staged(&fixture, kept);
            assert_eq!(bound_session(&fixture), first.session);

            fixture.edit(PUSHED_AGAIN, PUSHED_ONCE_MORE);
            let moved = staged(&fixture, Ok(std::slice::from_ref(&second))).unwrap();
            assert!(moved.change.widens, "{}", moved.change.context);
            publish_staged(&fixture, moved);
            assert_eq!(bound_session(&fixture), second.session);
        }

        #[test]
        fn binding_a_messaging_name_names_the_session_that_holds_it() {
            let fixture = watcher();
            let (first, second) = (holder(FIRST_TITLE), holder(SECOND_TITLE));
            publish_staged(
                &fixture,
                staged(&fixture, Ok(std::slice::from_ref(&first))).unwrap(),
            );
            let holders = std::slice::from_ref(&second);

            let stale = rebind_session(&fixture.apps, holders, WATCHER, BUILDER, &first.session);
            let by_title = rebind_session(&fixture.apps, holders, WATCHER, BUILDER, &second.title);
            let unheld = rebind_session(&fixture.apps, &[], WATCHER, BUILDER, &second.session);

            assert!(stale.is_err(), "{stale:?}");
            assert_eq!(by_title.unwrap().connection, second.session);
            assert_eq!(
                unheld.err(),
                Some(BindingError::NoSession(BUILDER.to_owned()).to_string())
            );
        }
    }
}
