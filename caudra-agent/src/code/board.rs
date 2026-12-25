use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

use caudra_config::{ToolKey, spaces::SpaceContext};
use caudra_storage::{
    StateDir,
    board::{Board, BoardCard, BoardError, BoardLane, CardEdit, LinkKind, NewCard, Placement},
    checkout,
    id::{Card, CardId, LaneId, SessionId},
    origin_spool::OriginSpool,
    projects::{local_project_id, repository_project_id},
    sessions::{SessionDatabase, private_sessions},
    spaces::Access,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use tracing::warn;

use super::{
    args::{bind, required_text},
    gateway::Permission,
    module::{CallFailure, HostCallPlan, HostModule, MemberDoc, ModuleDoc, Prepared, Reach},
    names::BOARD_MODULE,
    output::CodeCall,
    runner::{ScriptCall, ScriptError, ScriptErrorKind},
    types::{Fallback, Param, Type},
};
use crate::{
    mcp::output::{McpBlock, McpOutput},
    permissions::{
        BOARD_RESOURCE, PermissionExecutorKind, PermissionResource, PermissionResourceAccess,
        PermissionResourceKind, PermissionRisk, PermissionSubject,
    },
    projects::{ProjectsError, bound_folders, current_access},
    tools::{
        CODE_TOOL_NAME, ToolContext, ToolFailure, native,
        registry::{PermissionIntent, PermissionScopes},
    },
};

const LIST: &str = "list";
const READ: &str = "read";
const CREATE: &str = "create";
const UPDATE: &str = "update";
const MOVE: &str = "move";
const LINK: &str = "link";
const UNLINK: &str = "unlink";
const ID: &str = "id";
const OPTIONS: &str = "options";
const UNSAVED: &str = "board is unavailable: this session has no stored conversation";
const NO_REPOSITORY: &str = "board is unavailable: cannot resolve repository";
const NO_ACCESS: &str =
    "board is unavailable: this folder belongs to no project this space may use";
const READ_SHARE: &str =
    "this space may only read this folder's project, so it cannot change the board";
const BOTH_PLACEMENTS: &str = "board.move() accepts before or after, not both";
const LANE_DESCRIPTION: &str = "Lane id or name, matched case-insensitively.";
const CARD_PARAM: Param = Param::required(ID, Type::Str, "Card id from this repository's board.");
const DESCRIPTION_PARAM: Param = Param::optional(
    "description",
    Type::Str,
    Fallback::Null,
    "Card description.",
);
const LABELS_PARAM: Param = Param::optional(
    "labels",
    Type::List(&Type::Str),
    Fallback::Null,
    "Replace the card's labels.",
);
const LANE_PARAM: Param = Param::optional("lane", Type::Str, Fallback::Null, LANE_DESCRIPTION);
const ARCHIVED_PARAM: Param = Param::optional(
    "archived",
    Type::Bool,
    Fallback::Null,
    "Whether the card is archived.",
);

pub static DOC: ModuleDoc = ModuleDoc {
    cues: &["kanban", "card", "ticket", "backlog", "lane"],
    namespace: BOARD_MODULE,
    reach: Reach::Local,
    summary: "`board`: this repository's kanban board; cards, tickets, lanes, backlog, card links",
    page: "The personal board shared by this repository's worktrees. Cards and lanes belong to this repository only. Reads need no approval. Writes ask permission and are unavailable in plan or read-only mode. Unsaved sessions cannot use the board. Card ids look like `card_01jcz6vq8hf3t9xw2y5kbn4m7a` and lane ids like `lane_…`. Returned keys are camelCase; timestamps are Unix milliseconds. When you finish work on a card, move it to the review lane rather than a lane flagged done, and leave done to the user unless asked.",
    members: &[
        MemberDoc {
            name: LIST,
            params: &[
                LANE_PARAM,
                Param::optional("label", Type::Str, Fallback::Null, "Exact label to match."),
                Param::optional(
                    "query",
                    Type::Str,
                    Fallback::Null,
                    "Case-insensitive substring of title or description.",
                ),
                ARCHIVED_PARAM,
            ],
            returns: Type::Dict,
            replay_safe: true,
            read_first: false,
            page: "Returns {lanes, cards} in board order. Each lane has id, name and done. Cards include lane, laneName, description, labels, revision, timestamps, sessions and refs. By default lists unarchived cards; archived: true lists only archived cards. Filters combine. Use read(id) for derived commits.",
        },
        MemberDoc {
            name: READ,
            params: &[CARD_PARAM],
            returns: Type::Dict,
            replay_safe: true,
            read_first: false,
            page: "Returns the card, including archived cards, with description, labels, laneName, revision, sessions, refs and commits. Sessions contain session, how and linkedAt; refs contain kind and value; derived commits contain commit and session. Re-read before retrying a stale update.",
        },
        MemberDoc {
            name: CREATE,
            params: &[Param::required(
                OPTIONS,
                Type::Object(&[
                    Param::required("title", Type::Str, "Nonempty card title."),
                    DESCRIPTION_PARAM,
                    LABELS_PARAM,
                    LANE_PARAM,
                ]),
                "The new card.",
            )],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Creates a card and returns it. The first lane is used when lane is omitted. Description and labels default to empty. Does not link a session; call link(id) to link this session.",
        },
        MemberDoc {
            name: UPDATE,
            params: &[
                CARD_PARAM,
                Param::required(
                    OPTIONS,
                    Type::Object(&[
                        Param::required("revision", Type::Int, "Revision last read."),
                        Param::optional("title", Type::Str, Fallback::Null, "Replacement title."),
                        DESCRIPTION_PARAM,
                        LABELS_PARAM,
                        ARCHIVED_PARAM,
                    ]),
                    "Fields to replace and the revision last read.",
                ),
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Replaces only supplied fields and returns the card. A stale revision throws with the current revision; read the card and reconcile your changes before retrying. archived: false restores an archived card.",
        },
        MemberDoc {
            name: MOVE,
            params: &[
                CARD_PARAM,
                Param::required(
                    OPTIONS,
                    Type::Object(&[
                        Param::required("lane", Type::Str, LANE_DESCRIPTION),
                        Param::optional(
                            "before",
                            Type::Str,
                            Fallback::Null,
                            "Card id in the destination lane.",
                        ),
                        Param::optional(
                            "after",
                            Type::Str,
                            Fallback::Null,
                            "Card id in the destination lane.",
                        ),
                    ]),
                    "Destination and optional placement.",
                ),
            ],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Moves a card and returns it. Specify at most one of before and after; omit both to append to the lane. Moving increments the revision.",
        },
        MemberDoc {
            name: LINK,
            params: &[CARD_PARAM],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Links only the calling session with kind agent, then returns the card. Does not accept a session id.",
        },
        MemberDoc {
            name: UNLINK,
            params: &[CARD_PARAM],
            returns: Type::Dict,
            replay_safe: false,
            read_first: false,
            page: "Unlinks only the calling session, then returns the card. Other sessions' links remain unchanged.",
        },
    ],
};

pub struct BoardModule {
    state: Option<StateDir>,
}

impl BoardModule {
    pub fn for_session(ctx: &ToolContext) -> Self {
        Self {
            state: ctx
                .session_id
                .as_ref()
                .and_then(|_| StateDir::resolve().ok())
                .filter(|state| !state.is_ephemeral()),
        }
    }
}

impl HostModule for BoardModule {
    fn doc(&self) -> &'static ModuleDoc {
        &DOC
    }

    fn unavailable(&self) -> Option<String> {
        self.state.is_none().then(|| UNSAVED.to_owned())
    }

    fn prepare(&self, ctx: &ToolContext, call: ScriptCall) -> Prepared {
        if let Some(reason) = self.unavailable() {
            return Prepared::Plan(Err(runtime(reason)));
        }
        let (Some(state), Some(session)) = (
            self.state.clone(),
            ctx.session_id.as_ref().map(|session| session.id()),
        ) else {
            return Prepared::Plan(Err(runtime(UNSAVED)));
        };
        let (operation, arguments) = match Operation::parse(&call) {
            Ok(parsed) => parsed,
            Err(error) => return Prepared::Plan(Err(error)),
        };
        let cwd = ctx.permissions.project_cwd();
        let space = ctx.space.clone();
        Prepared::Later(Box::pin(async move {
            let read_only = operation.read_only();
            let (registry, folder) = (state.clone(), cwd.clone());
            let repository = smol::unblock(move || {
                let repository = repository_key(&folder)
                    .map_err(|error| runtime(format!("{NO_REPOSITORY}: {error}")))?;
                if !read_only {
                    check_access(&space, &registry, &folder, &repository, read_only)?;
                }
                Ok::<_, ScriptError>(repository)
            })
            .await?;
            let permission = if read_only {
                Permission::none()
            } else {
                write_permission(&repository)
            };
            let summary = operation.summary(&call.name);
            let row = CodeCall {
                server: BOARD_MODULE.to_owned(),
                tool: call.name,
                called_as: summary.clone(),
                input: Value::Object(arguments),
                ..CodeCall::default()
            };
            Ok(Box::new(HostCallPlan {
                row,
                permission,
                read_only,
                run: Box::new(move |ctx| {
                    Box::pin(async move {
                        let value = smol::unblock(move || {
                            check_access(&ctx.space, &state, &cwd, &repository, read_only)?;
                            let database = SessionDatabase::open_state(&state).map_err(runtime)?;
                            database
                                .local_session_cwd(session)
                                .map_err(runtime)?
                                .ok_or_else(|| runtime(UNSAVED))?;
                            operation.execute(&database, &state, &repository, session)
                        })
                        .await
                        .map_err(|error| {
                            let failure = match error.kind {
                                ScriptErrorKind::Permission => ToolFailure::Denied,
                                _ => ToolFailure::Other,
                            };
                            CallFailure::new(failure, error.message)
                        })?;
                        Ok((
                            McpOutput {
                                blocks: vec![McpBlock::Text { text: summary }],
                                structured: Some(value.clone()),
                                ..McpOutput::default()
                            },
                            value,
                        ))
                    })
                }),
            }))
        }))
    }
}

/// Refuses what the agents of `space` may not do with the board `repository`
/// that the folder `cwd` shows. A change is checked before the user is asked
/// about it, and every call once it runs.
fn check_access(
    space: &SpaceContext,
    state: &StateDir,
    cwd: &Path,
    repository: &Path,
    read_only: bool,
) -> Result<(), ScriptError> {
    let refused = |reason| Err(ScriptError::new(ScriptErrorKind::Permission, reason));
    let access = current_access(space, || {
        Ok(bound_folders(state)?.keeper(&folder_of(cwd, repository), Some(repository)))
    });
    let access = access.map_err(|error| match error {
        ProjectsError::Space(refusal) => refusal.into(),
        error => runtime(error),
    })?;
    match access {
        None => refused(NO_ACCESS),
        Some(Access::Read) if !read_only => refused(READ_SHARE),
        Some(_) => Ok(()),
    }
}

/// The id of the folder whose board `repository` is. That is not the one `cwd`
/// is in when its `.git` file leads to a repository that does not list it.
fn folder_of(cwd: &Path, repository: &Path) -> String {
    let own = match checkout::discover(cwd) {
        Some(checkout) => checkout.repository.as_path() == repository,
        None => cwd.canonicalize().is_ok_and(|cwd| cwd == repository),
    };
    match own {
        true => local_project_id(cwd),
        false => repository_project_id(repository),
    }
}

/// The key of the board `root` shows, as commit origins are keyed: the
/// canonical git common directory of the repository `root` is in, shared by
/// all its worktrees, else `root` itself, canonical, outside any repository.
#[expect(
    clippy::disallowed_methods,
    reason = "a metadata helper: reads only the repository's paths"
)]
pub fn repository_key(root: &Path) -> io::Result<PathBuf> {
    match workcell_git::discover(root) {
        Ok(repository) => repository.common_dir().canonicalize(),
        Err(error) if error.is_not_found() => root.canonicalize(),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// The sessions a held private lease hides, but the calling one.
fn hidden_sessions(
    state: &StateDir,
    session: SessionId,
) -> Result<HashSet<SessionId>, ScriptError> {
    let mut hidden = private_sessions(state).map_err(runtime)?;
    hidden.remove(&session);
    Ok(hidden)
}

/// Stores the commits sessions made since the spool was last read. Reading
/// the board goes on without them when the spool cannot be read.
fn ingest_commits(database: &SessionDatabase, state: &StateDir) {
    if let Err(error) = database.ingest_origin_spool(&OriginSpool::new(state)) {
        warn!(%error, "could not store the commits waiting in the commit spool");
    }
}

fn write_permission(repository: &Path) -> Permission {
    let value = repository.to_string_lossy().into_owned();
    let intent = PermissionIntent::new(
        PermissionScopes::single(format!("{BOARD_RESOURCE}:{value}")),
        vec![PermissionResource {
            kind: PermissionResourceKind::Custom {
                name: BOARD_RESOURCE.to_owned(),
            },
            value: value.clone(),
            access: Some(PermissionResourceAccess::Write),
            protected: false,
            requires_prompt: false,
            attributes: Default::default(),
        }],
        PermissionRisk::Low,
    );
    Permission::ask(
        ToolKey::native(CODE_TOOL_NAME),
        intent,
        Some((
            PermissionSubject::Native {
                owner: native::OWNER.into(),
                contract: native::code::permission_contract().into(),
            },
            PermissionExecutorKind::Native,
        )),
    )
    .with_context(format!("Updates the board for {value}"))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListOptions {
    lane: Option<String>,
    label: Option<String>,
    query: Option<String>,
    #[serde(default)]
    archived: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateOptions {
    title: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    labels: Vec<String>,
    lane: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateOptions {
    revision: u64,
    title: Option<String>,
    description: Option<String>,
    labels: Option<Vec<String>>,
    archived: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MoveOptions {
    lane: String,
    before: Option<CardId>,
    after: Option<CardId>,
}

enum Operation {
    List(ListOptions),
    Read(CardId),
    Create(CreateOptions),
    Update(CardId, UpdateOptions),
    Move(CardId, String, Placement<Card>),
    Link(CardId),
    Unlink(CardId),
}

impl Operation {
    fn parse(call: &ScriptCall) -> Result<(Self, Map<String, Value>), ScriptError> {
        let member = DOC.member(&call.name).ok_or_else(|| {
            ScriptError::new(ScriptErrorKind::Attribute, DOC.no_member(&call.name))
        })?;
        let helper = DOC.qualified(member);
        let arguments = bind(&helper, &member.param_names(), call)?;
        let id = || {
            required_text(&arguments, &helper, ID)?
                .parse()
                .map_err(value_error)
        };
        let options = || arguments.get(OPTIONS).cloned().unwrap_or(Value::Null);
        let operation = match call.name.as_str() {
            LIST => Ok(Self::List(parse_options(
                Value::Object(arguments.clone()),
                &helper,
            )?)),
            READ => Ok(Self::Read(id()?)),
            CREATE => Ok(Self::Create(parse_options(options(), &helper)?)),
            UPDATE => Ok(Self::Update(id()?, parse_options(options(), &helper)?)),
            MOVE => {
                let options: MoveOptions = parse_options(options(), &helper)?;
                let placement = match (options.before, options.after) {
                    (Some(_), Some(_)) => return Err(value_error(BOTH_PLACEMENTS)),
                    (Some(id), None) => Placement::Before(id),
                    (None, Some(id)) => Placement::After(id),
                    (None, None) => Placement::End,
                };
                Ok(Self::Move(id()?, options.lane, placement))
            }
            LINK => Ok(Self::Link(id()?)),
            UNLINK => Ok(Self::Unlink(id()?)),
            _ => Err(ScriptError::new(
                ScriptErrorKind::Attribute,
                DOC.no_member(&call.name),
            )),
        }?;
        Ok((operation, arguments))
    }

    fn read_only(&self) -> bool {
        matches!(self, Self::List(_) | Self::Read(_))
    }

    fn summary(&self, method: &str) -> String {
        let argument = match self {
            Self::List(_) => return format!("{BOARD_MODULE}.{method}"),
            Self::Create(options) => Value::from(options.title.clone()),
            Self::Read(id)
            | Self::Update(id, _)
            | Self::Move(id, _, _)
            | Self::Link(id)
            | Self::Unlink(id) => Value::from(id.to_string()),
        };
        format!("{BOARD_MODULE}.{method} {argument}")
    }

    fn execute(
        self,
        database: &SessionDatabase,
        state: &StateDir,
        repository: &Path,
        session: SessionId,
    ) -> Result<Value, ScriptError> {
        let hidden = hidden_sessions(state, session)?;
        let lanes = || {
            database
                .board(repository)
                .map(|board| board.lanes)
                .map_err(runtime)
        };
        let id = match self {
            Self::List(options) => {
                let board = database.read_board(repository).map_err(runtime)?;
                return list_value(&board, options, &hidden);
            }
            Self::Read(id) => {
                ingest_commits(database, state);
                let mut value = read_card(database, repository, id, &hidden)?;
                let commits = database.card_commits(repository, id).map_err(runtime)?;
                value["commits"] = commits
                    .iter()
                    .filter(|(_, origin)| !hidden.contains(&origin.session))
                    .map(|(commit, origin)| json!({"commit": commit, "session": origin.session}))
                    .collect();
                return Ok(value);
            }
            Self::Create(options) => {
                let lane = match options.lane.as_deref() {
                    Some(lane) => Some(resolve_lane(&lanes()?, lane)?),
                    None => None,
                };
                let card = NewCard {
                    title: options.title,
                    description: options.description,
                    labels: options.labels,
                    lane,
                };
                database.create_card(repository, card).map_err(runtime)?.id
            }
            Self::Update(id, options) => {
                let edit = CardEdit {
                    title: options.title,
                    description: options.description,
                    labels: options.labels,
                    archived: options.archived,
                    lane: None,
                };
                database
                    .update_card(repository, id, options.revision, edit)
                    .map_err(runtime)?;
                id
            }
            Self::Move(id, lane, placement) => {
                let lane = resolve_lane(&lanes()?, &lane)?;
                database
                    .move_card(repository, id, lane, placement)
                    .map_err(runtime)?;
                id
            }
            Self::Link(id) => {
                database
                    .link_card_session(repository, id, session, LinkKind::Agent)
                    .map_err(runtime)?;
                id
            }
            Self::Unlink(id) => {
                database
                    .unlink_card_session(repository, id, session)
                    .map_err(runtime)?;
                id
            }
        };
        read_card(database, repository, id, &hidden)
    }
}

fn parse_options<T: DeserializeOwned>(value: Value, helper: &str) -> Result<T, ScriptError> {
    serde_json::from_value(value)
        .map_err(|error| ScriptError::new(ScriptErrorKind::Type, format!("{helper}(): {error}")))
}

fn resolve_lane(lanes: &[BoardLane], requested: &str) -> Result<LaneId, ScriptError> {
    if let Ok(id) = requested.parse::<LaneId>()
        && lanes.iter().any(|lane| lane.id == id)
    {
        return Ok(id);
    }
    let name = requested.to_lowercase();
    let mut matches = lanes.iter().filter(|lane| lane.name.to_lowercase() == name);
    let lane = matches
        .next()
        .ok_or_else(|| value_error(format!("No lane named {requested:?} on this board")))?;
    if matches.next().is_some() {
        return Err(value_error(format!(
            "More than one lane is named {requested:?}; use a lane id"
        )));
    }
    Ok(lane.id)
}

fn find_card(board: &Board, id: CardId) -> Result<&BoardCard, ScriptError> {
    board
        .cards
        .iter()
        .find(|card| card.id == id)
        .ok_or_else(|| value_error(BoardError::CardNotFound(id)))
}

fn read_card(
    database: &SessionDatabase,
    repository: &Path,
    id: CardId,
    hidden: &HashSet<SessionId>,
) -> Result<Value, ScriptError> {
    let board = database.read_board(repository).map_err(runtime)?;
    Ok(card_value(find_card(&board, id)?, &board.lanes, hidden))
}

fn list_value(
    board: &Board,
    options: ListOptions,
    hidden: &HashSet<SessionId>,
) -> Result<Value, ScriptError> {
    let lane = options
        .lane
        .as_deref()
        .map(|lane| resolve_lane(&board.lanes, lane))
        .transpose()?;
    let query = options.query.map(|query| query.to_lowercase());
    let cards: Vec<_> = board
        .cards
        .iter()
        .filter(|card| {
            card.archived_at.is_some() == options.archived
                && lane.is_none_or(|lane| card.lane == lane)
                && options
                    .label
                    .as_ref()
                    .is_none_or(|label| card.labels.contains(label))
                && query.as_ref().is_none_or(|query| {
                    card.title.to_lowercase().contains(query)
                        || card.description.to_lowercase().contains(query)
                })
        })
        .map(|card| card_value(card, &board.lanes, hidden))
        .collect();
    let lanes: Vec<_> = board
        .lanes
        .iter()
        .map(|lane| json!({"id": lane.id, "name": lane.name, "done": lane.done}))
        .collect();
    Ok(json!({"lanes": lanes, "cards": cards}))
}

fn card_value(card: &BoardCard, lanes: &[BoardLane], hidden: &HashSet<SessionId>) -> Value {
    let sessions: Vec<_> = card
        .sessions
        .iter()
        .filter(|link| !hidden.contains(&link.session))
        .map(|link| json!({"session": link.session, "how": link.how, "linkedAt": link.linked_at}))
        .collect();
    let refs: Vec<_> = card
        .refs
        .iter()
        .map(|reference| json!({"kind": reference.kind, "value": reference.value}))
        .collect();
    json!({
        "id": card.id, "lane": card.lane,
        "laneName": lanes.iter().find(|lane| lane.id == card.lane).map(|lane| &lane.name),
        "title": card.title, "description": card.description, "labels": card.labels,
        "revision": card.revision, "createdAt": card.created_at, "updatedAt": card.updated_at,
        "archivedAt": card.archived_at, "sessions": sessions, "refs": refs,
    })
}

fn runtime(message: impl ToString) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Runtime, message.to_string())
}
fn value_error(message: impl ToString) -> ScriptError {
    ScriptError::new(ScriptErrorKind::Value, message.to_string())
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        process::Command,
        sync::Arc,
    };

    use caudra_config::PermissionsConfig;
    use caudra_storage::{
        StateDir,
        board::{CardRef, LinkKind, NewCard, RefKind},
        id::{CardId, SessionId, SessionRef, SpaceId},
        origin_spool::{OriginSpool, SpoolEvent},
        project_registry::DecidedBy,
        sessions::{SessionDatabase, SessionLease},
        spaces::{Access, GENERAL, ItemKind},
    };
    use serde_json::{Map, Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::{
        BOTH_PLACEMENTS, BoardModule, CREATE, ID, LINK, LIST, MOVE, NO_ACCESS, Operation, READ,
        READ_SHARE, UNLINK, UNSAVED, UPDATE, repository_key, resolve_lane,
    };
    use crate::{
        AgentMode,
        code::{
            gateway::Gateway,
            module::{HostModule, Prepared},
            names::BOARD_MODULE,
            runner::{ScriptCall, ScriptErrorKind, ScriptHost, ScriptReply},
        },
        history::tests::seed,
        permissions::{PERMISSION_DENIED_PREFIX, PermissionManager, PermissionMode},
        projects,
        spaces::tests::Fixture as SpaceFixture,
        tools::{ToolContext, ToolFailure, test_support::stub_ctx_with_permissions},
        worktree::git::fixture::Repository,
    };

    const TITLE: &str = "Fix login";
    const DESCRIPTION: &str = "Retry expired tokens";
    const LABEL: &str = "bug";
    const TODO: &str = "Todo";
    const CARD_ID: &str = "CWfg49Sf3eSnFsm37DvcY";
    const STALE_HINT: &str = "it is at revision 2; reload it and edit again";
    const PLAN_FILE: &str = "/tmp/caudra-board-plan.md";
    const PLAN_REFUSAL: &str = "plan mode allows only calls that change nothing";
    const BAD_LABELS: &str = "board.create(): invalid type: string \"bug\", expected a sequence";
    const MISSING_REVISION: &str = "board.update(): missing field `revision`";
    const GIT: &str = "git";
    const COMMIT: &str = "initial";
    const COMMIT_ID: &str = "0123456789012345678901234567890123456789";
    const BRANCH: &str = "fix-login";

    struct Fixture {
        project: TempDir,
        state: TempDir,
        ctx: ToolContext,
    }

    impl Fixture {
        fn new(mode: AgentMode, permission_mode: PermissionMode) -> Self {
            let project = TempDir::new().unwrap();
            let state = TempDir::new().unwrap();
            let ctx = session_ctx(state.path(), project.path(), &mode, permission_mode);
            Self {
                project,
                state,
                ctx,
            }
        }

        fn state_dir(&self) -> StateDir {
            StateDir::from_path(self.state.path().to_owned())
        }

        fn database(&self) -> SessionDatabase {
            SessionDatabase::open_state(&self.state_dir()).unwrap()
        }

        fn gateway(&self) -> Gateway {
            gateway(self.ctx.clone(), self.state_dir())
        }

        fn card(&self) -> CardId {
            self.database()
                .create_card(
                    self.project.path(),
                    NewCard {
                        title: TITLE.to_owned(),
                        ..NewCard::default()
                    },
                )
                .unwrap()
                .id
        }
    }

    /// What a session stored in `state` that works in `folder` runs calls with.
    fn session_ctx(
        state: &Path,
        folder: &Path,
        mode: &AgentMode,
        permission_mode: PermissionMode,
    ) -> ToolContext {
        let session = seed(state, &folder.to_string_lossy(), &[]);
        let permissions = Arc::new(PermissionManager::new_nonpersistent(
            PermissionsConfig::default(),
            folder.to_owned(),
            Arc::default(),
        ));
        permissions.set_session_mode(Some(permission_mode));
        let mut ctx = stub_ctx_with_permissions(mode, permissions);
        ctx.session_id = Some(SessionRef::from_id(session));
        ctx
    }

    fn gateway(ctx: ToolContext, state: StateDir) -> Gateway {
        Gateway::new(ctx, vec![Arc::new(BoardModule { state: Some(state) })])
    }

    /// The replies to a read and a write from a space that has `access` to the
    /// folder's project, which belongs to another one.
    fn from_another_space(access: Option<Access>) -> [ScriptReply; 2] {
        let (spaces, ctx) = sharing(access);
        read_and_write(&spaces, ctx)
    }

    fn read_and_write(spaces: &SpaceFixture, ctx: ToolContext) -> [ScriptReply; 2] {
        let gateway = gateway(ctx, spaces.state.clone());
        let card = vec![json!({"title": TITLE})];
        [(LIST, vec![]), (CREATE, card)].map(|(method, args)| invoke(&gateway, method, args))
    }

    /// A folder whose project belongs to one space, and a session that works
    /// there in another space, which has `access` to the project.
    fn sharing(access: Option<Access>) -> (SpaceFixture, ToolContext) {
        let spaces = SpaceFixture::new(DecidedBy::Operator);
        spaces.share(ItemKind::Project, &spaces.project.to_string(), access);
        let ctx = session_of(&spaces, spaces.other, &spaces.cwd);
        (spaces, ctx)
    }

    /// A session of `space` that works in `folder`.
    fn session_of(spaces: &SpaceFixture, space: SpaceId, folder: &Path) -> ToolContext {
        let state = spaces.state.path();
        let mut ctx = session_ctx(state, folder, &AgentMode::Build, PermissionMode::Yolo);
        ctx.space = spaces.context(space);
        ctx
    }

    fn call(method: &str, args: Vec<Value>) -> ScriptCall {
        ScriptCall {
            namespace: Some(BOARD_MODULE.to_owned()),
            name: method.to_owned(),
            args,
            kwargs: Map::new(),
            timeout: None,
            key: None,
        }
    }

    fn invoke(gateway: &Gateway, method: &str, args: Vec<Value>) -> ScriptReply {
        let call = gateway.javascript_call(Some(BOARD_MODULE), method, args);
        smol::block_on(gateway.call(call).reply())
    }

    #[test_case(CREATE, vec![json!({"title": TITLE, "labels": LABEL})], BAD_LABELS; "labels_are_an_array")]
    #[test_case(UPDATE, vec![json!(CARD_ID), json!({"title": TITLE})], MISSING_REVISION; "revision_is_required")]
    #[test_case(MOVE, vec![json!(CARD_ID), json!({"lane": TODO, "before": CARD_ID, "after": CARD_ID})], BOTH_PLACEMENTS; "placement_is_exclusive")]
    fn invalid_arguments(method: &str, args: Vec<Value>, expected: &str) {
        let error = Operation::parse(&call(method, args)).err().unwrap();
        assert_eq!(error.message, expected);
    }

    #[test_case(LINK; "link")]
    #[test_case(UNLINK; "unlink")]
    fn rejects_another_session_argument(method: &str) {
        assert!(Operation::parse(&call(method, vec![json!(CARD_ID), json!(CARD_ID)])).is_err());
        let mut request = call(method, vec![json!(CARD_ID)]);
        request.kwargs.insert("session".to_owned(), json!(CARD_ID));
        assert!(Operation::parse(&request).is_err());
    }

    #[test_case("todo"; "lowercase")]
    #[test_case("tOdO"; "mixed_case")]
    fn resolves_lane_names_and_ids(name: &str) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let board = fixture.database().board(fixture.project.path()).unwrap();
        let todo = board.lanes.iter().find(|lane| lane.name == TODO).unwrap();
        assert_eq!(resolve_lane(&board.lanes, name).unwrap(), todo.id);
        assert_eq!(
            resolve_lane(&board.lanes, &todo.id.to_string()).unwrap(),
            todo.id
        );
    }

    #[test_case(AgentMode::Plan(PathBuf::from(PLAN_FILE)); "plan_mode")]
    #[test_case(AgentMode::ReadOnly; "read_only_mode")]
    fn gateway_refuses_every_write_before_execution(mode: AgentMode) {
        let fixture = Fixture::new(mode.clone(), PermissionMode::Yolo);
        let id = fixture.card();
        let before = fixture.database().board(fixture.project.path()).unwrap();
        let gateway = fixture.gateway();
        let requests = [
            (CREATE, vec![json!({"title": TITLE})]),
            (
                UPDATE,
                vec![json!(id), json!({"revision": 1, "title": TITLE})],
            ),
            (MOVE, vec![json!(id), json!({"lane": TODO})]),
            (LINK, vec![json!(id)]),
            (UNLINK, vec![json!(id)]),
        ];
        for (method, args) in requests {
            let error = invoke(&gateway, method, args).unwrap_err();
            assert_eq!(error.kind, ScriptErrorKind::Permission);
            if mode.is_planning() {
                assert!(error.message.starts_with(PLAN_REFUSAL));
            }
        }
        assert!(invoke(&gateway, LIST, vec![]).is_ok());
        assert!(invoke(&gateway, READ, vec![json!(id)]).is_ok());
        assert_eq!(
            fixture.database().board(fixture.project.path()).unwrap(),
            before
        );
    }

    #[test_case((); "reads_are_silent_writes_ask")]
    fn permission_boundary(_: ()) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Ask);
        let gateway = fixture.gateway();
        assert!(invoke(&gateway, LIST, vec![]).is_ok());
        let error = invoke(&gateway, CREATE, vec![json!({"title": TITLE})]).unwrap_err();
        assert_eq!(error.kind, ScriptErrorKind::Permission);
        assert!(error.message.starts_with(PERMISSION_DENIED_PREFIX));
        assert!(
            fixture
                .database()
                .board(fixture.project.path())
                .unwrap()
                .cards
                .is_empty()
        );
    }

    #[test]
    fn a_read_share_refuses_board_writes() {
        let [read, written] = from_another_space(Some(Access::Read));
        assert!(read.is_ok());
        assert_eq!(written.unwrap_err().message, READ_SHARE);
        assert!(
            from_another_space(Some(Access::Use))
                .iter()
                .all(Result::is_ok)
        );
    }

    #[test_case(""; "in_its_folder")]
    #[test_case(BRANCH; "in_a_folder_inside_it")]
    fn an_unshared_project_is_refused(folder: &str) {
        let spaces = SpaceFixture::new(DecidedBy::Operator);
        let folder = spaces.cwd.join(folder);
        fs::create_dir_all(&folder).unwrap();
        for space in [spaces.other, GENERAL] {
            for reply in read_and_write(&spaces, session_of(&spaces, space, &folder)) {
                assert_eq!(reply.unwrap_err().message, NO_ACCESS);
            }
        }
        for reply in read_and_write(&spaces, session_of(&spaces, spaces.home, &folder)) {
            assert!(reply.is_ok());
        }
    }

    #[test_case(".git", "gitdir: "; "by_a_link")]
    #[test_case("commondir", ""; "as_a_part_of_it")]
    fn a_folder_that_leads_to_a_repository_of_another_space_shows_no_board(file: &str, key: &str) {
        let spaces = SpaceFixture::new(DecidedBy::Operator);
        let repository = Repository::new();
        let root = &repository.root;
        projects::bind(&spaces.state, root, spaces.project, DecidedBy::Operator).unwrap();
        let folder = repository.sibling(BRANCH);
        fs::create_dir(&folder).unwrap();
        fs::copy(root.join(".git/HEAD"), folder.join("HEAD")).unwrap();
        let link = format!("{key}{}\n", root.join(".git").display());
        for file in [file, "gitdir"] {
            fs::write(folder.join(file), &link).unwrap();
        }
        assert_eq!(
            repository_key(&folder).unwrap(),
            repository_key(root).unwrap()
        );

        for reply in read_and_write(&spaces, session_of(&spaces, GENERAL, &folder)) {
            assert_eq!(reply.unwrap_err().message, NO_ACCESS);
        }
    }

    #[test]
    fn a_share_withdrawn_before_a_change_runs_stops_it() {
        let (spaces, ctx) = sharing(Some(Access::Use));
        let module = BoardModule {
            state: Some(spaces.state.clone()),
        };
        let create = call(CREATE, vec![json!({"title": TITLE})]);
        let Prepared::Later(preparing) = module.prepare(&ctx, create) else {
            panic!("the board prepares off the executor");
        };
        let plan = smol::block_on(preparing).unwrap();
        spaces.share(ItemKind::Project, &spaces.project.to_string(), None);

        let refused = smol::block_on((plan.run)(ctx)).err().unwrap();

        assert_eq!(refused.failure, ToolFailure::Denied);
        assert_eq!(refused.error, NO_ACCESS);
    }

    #[test_case((); "stale_revision_is_actionable")]
    fn stale_update_reports_current_revision(_: ()) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let gateway = fixture.gateway();
        let card = invoke(&gateway, CREATE, vec![json!({"title": TITLE})]).unwrap();
        let edit = vec![
            card[ID].clone(),
            json!({"revision": 1, "description": DESCRIPTION}),
        ];
        let updated = invoke(&gateway, UPDATE, edit.clone()).unwrap();
        assert_eq!(updated["revision"], 2);
        let error = invoke(&gateway, UPDATE, edit).unwrap_err();
        assert!(error.message.contains(STALE_HINT), "{}", error.message);
        assert_eq!(
            invoke(&gateway, READ, vec![card[ID].clone()]).unwrap()["description"],
            DESCRIPTION
        );
    }

    #[test_case((); "own_session_only")]
    fn link_and_unlink_preserve_other_sessions(_: ()) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let other = seed(
            fixture.state.path(),
            &fixture.project.path().to_string_lossy(),
            &[],
        );
        let id = fixture.card();
        fixture
            .database()
            .link_card_session(fixture.project.path(), id, other, LinkKind::Manual)
            .unwrap();
        let gateway = fixture.gateway();
        let linked = invoke(&gateway, LINK, vec![json!(id)]).unwrap();
        let sessions = linked["sessions"].as_array().unwrap();
        let own = fixture.ctx.session_id.as_ref().unwrap().id();
        assert_eq!(sessions.len(), 2);
        assert!(
            sessions
                .iter()
                .any(|link| link["session"] == json!(own) && link["how"] == json!(LinkKind::Agent))
        );
        let unlinked = invoke(&gateway, UNLINK, vec![json!(id)]).unwrap();
        assert_eq!(unlinked["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(unlinked["sessions"][0]["session"], json!(other));
    }

    #[test_case((); "private_lease")]
    fn private_sessions_are_hidden_but_the_callers_own(_: ()) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let hidden = seed(
            fixture.state.path(),
            &fixture.project.path().to_string_lossy(),
            &[],
        );
        let id = fixture.card();
        let database = fixture.database();
        database
            .link_card_session(fixture.project.path(), id, hidden, LinkKind::Manual)
            .unwrap();
        database
            .record_commit_origin(fixture.project.path(), COMMIT_ID, hidden)
            .unwrap();
        let _lease = SessionLease::acquire_private(&fixture.state_dir(), hidden, true).unwrap();
        let gateway = fixture.gateway();
        let own = fixture.ctx.session_id.as_ref().unwrap().id();

        let card = invoke(&gateway, LINK, vec![json!(id)]).unwrap();
        let read = invoke(&gateway, READ, vec![json!(id)]).unwrap();

        assert_eq!(card["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(card["sessions"][0]["session"], json!(own));
        assert_eq!(read["sessions"], card["sessions"]);
        assert_eq!(read["commits"], json!([]));
    }

    #[test_case((); "plan_mode_list")]
    fn reads_never_make_the_default_lanes(_: ()) {
        let fixture = Fixture::new(
            AgentMode::Plan(PathBuf::from(PLAN_FILE)),
            PermissionMode::Yolo,
        );

        let board = invoke(&fixture.gateway(), LIST, vec![]).unwrap();

        assert_eq!(board, json!({"lanes": [], "cards": []}));
        assert!(fixture.database().board_clocks().unwrap().is_empty());
    }

    #[test_case((); "refs_and_session_commits")]
    fn read_includes_refs_and_derived_commits(_: ()) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let id = fixture.card();
        let session = fixture.ctx.session_id.as_ref().unwrap().id();
        let database = fixture.database();
        database
            .add_card_ref(
                fixture.project.path(),
                id,
                CardRef {
                    kind: RefKind::Branch,
                    value: BRANCH.to_owned(),
                },
            )
            .unwrap();
        OriginSpool::new(&fixture.state_dir())
            .write(&[SpoolEvent::Made {
                session,
                repository: fixture.project.path().to_owned(),
                commit: COMMIT_ID.to_owned(),
            }])
            .unwrap();
        let gateway = fixture.gateway();
        invoke(&gateway, LINK, vec![json!(id)]).unwrap();
        let card = invoke(&gateway, READ, vec![json!(id)]).unwrap();
        assert_eq!(
            card["refs"],
            json!([{"kind": RefKind::Branch, "value": BRANCH}])
        );
        assert_eq!(
            card["commits"],
            json!([{"commit": COMMIT_ID, "session": session}])
        );
        assert!(card["createdAt"].is_number());
        assert!(card["sessions"][0]["linkedAt"].is_number());
    }

    #[test_case(READ; "read")]
    #[test_case(LINK; "link")]
    #[test_case(UNLINK; "unlink")]
    fn cannot_reach_another_repository_card(method: &str) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let other = TempDir::new().unwrap();
        let id = fixture
            .database()
            .create_card(
                other.path(),
                NewCard {
                    title: TITLE.to_owned(),
                    ..NewCard::default()
                },
            )
            .unwrap()
            .id;
        assert!(invoke(&fixture.gateway(), method, vec![json!(id)]).is_err());
        assert!(
            fixture
                .database()
                .board(fixture.project.path())
                .unwrap()
                .cards
                .is_empty()
        );
    }

    #[test_case((); "session_must_be_persisted")]
    fn missing_stored_session_is_unavailable(_: ()) {
        let mut fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        fixture.ctx.session_id = Some(SessionRef::from_id(SessionId::generate()));
        let error = invoke(&fixture.gateway(), LIST, vec![]).unwrap_err();
        assert_eq!(error.message, UNSAVED);
    }

    #[test]
    fn an_unsaved_session_is_unavailable() {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let module = BoardModule { state: None };
        assert_eq!(module.unavailable().as_deref(), Some(UNSAVED));
        let gateway = Gateway::new(fixture.ctx, vec![Arc::new(module)]);
        let error = invoke(&gateway, LIST, vec![]).unwrap_err();
        assert!(error.message.contains(UNSAVED));
    }

    #[test_case((); "filter_move_and_archive")]
    fn filters_and_moves_cards(_: ()) {
        let fixture = Fixture::new(AgentMode::Build, PermissionMode::Yolo);
        let gateway = fixture.gateway();
        let card = invoke(&gateway, CREATE, vec![json!({"title": TITLE, "description": DESCRIPTION, "labels": [LABEL], "lane": TODO})]).unwrap();
        let first = fixture.card();
        let moved = invoke(
            &gateway,
            MOVE,
            vec![
                card[ID].clone(),
                json!({"lane": "Backlog", "before": first}),
            ],
        )
        .unwrap();
        assert_eq!(moved["revision"], 2);
        let found = invoke(
            &gateway,
            LIST,
            vec![json!({"lane": "backlog", "label": LABEL, "query": "TOKENS"})],
        )
        .unwrap();
        assert_eq!(found["cards"].as_array().unwrap().len(), 1);
        assert_eq!(found["cards"][0][ID], card[ID]);
        let ordered = invoke(&gateway, LIST, vec![]).unwrap();
        assert_eq!(ordered["cards"][0][ID], card[ID]);
        invoke(
            &gateway,
            UPDATE,
            vec![card[ID].clone(), json!({"revision": 2, "archived": true})],
        )
        .unwrap();
        let active = invoke(&gateway, LIST, vec![]).unwrap();
        assert_eq!(active["cards"].as_array().unwrap().len(), 1);
        let archived = invoke(&gateway, LIST, vec![json!({"archived": true})]).unwrap();
        assert_eq!(archived["cards"][0][ID], card[ID]);
    }

    #[test_case((); "worktrees_share_repository_key")]
    fn resolves_git_common_directory(_: ()) {
        let project = TempDir::new().unwrap();
        let linked = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let output = Command::new(GIT)
                .arg("-C")
                .arg(project.path())
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "--allow-empty",
            "-m",
            COMMIT,
        ]);
        let worktree = linked.path().join("linked");
        git(&["worktree", "add", "--detach", worktree.to_str().unwrap()]);
        assert_eq!(
            repository_key(project.path()).unwrap(),
            repository_key(&worktree).unwrap()
        );
        assert_eq!(
            repository_key(project.path()).unwrap(),
            project.path().join(".git").canonicalize().unwrap()
        );
        let plain = TempDir::new().unwrap();
        assert_eq!(
            repository_key(plain.path()).unwrap(),
            plain.path().canonicalize().unwrap()
        );
    }
}
