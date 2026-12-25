//! `memory`: notes kept across sessions, in the project's own `local`
//! collection or a shared one the session sees.
//!
//! Every write and delete is an entry in the collection's memory journal, and
//! the system prompt carries a view of the summary tree over that journal. `view`,
//! `zoom` and `search` read the tree and the journal; `read`, `write` and
//! `delete` act on one note by its name. Each call reconciles first, so a note
//! edited outside the tool is an entry before the call looks.

mod notes;

use std::borrow::Cow;
use std::io;
use std::iter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError};

use caudra_config::spaces::SpaceContext;
use caudra_config::{Effect, PermissionRule, ToolKey};
use caudra_providers::estimate_tokens;
use caudra_storage::StateDir;
use caudra_storage::memory_collections::Collection;
use caudra_storage::memory_journal::{
    EntryKind, EntryMeta, EntryOrigin, MemoryJournalError, Provenance,
};
use caudra_storage::projects::state_root;
use caudra_storage::spaces::Access;
use caudra_workspace::RecordScope;
use serde_json::{Value, json};
use tracing::warn;

use crate::decisions::memory_placement::{self, PlacedNote, Placement, PlacementAdvice, Verdict};
use crate::decisions::{DecisionFeature, NoteSink, PendingNote, counted};
use crate::memory::collections::{CATALOG, Collections, LOCAL};
use crate::memory::relevance::{self, COLLECTION_READ_HINT, Judge};
use crate::memory::search::{Candidate, Hit, MAX_HITS, terms};
use crate::memory::snapshot::EntryStatus;
use crate::memory::store::{MemoryError, MemoryStore, leaf_kind, local_dir, note_name};
use crate::memory::tree::{self, Part};
use crate::permissions::PermissionResourceAccess;
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure, ToolInvocation,
};
use crate::tools::schema::{ParamKind, ParamSchema, Property, to_json_schema, validate};
use crate::tools::{DescriptionContext, ToolContext};
use crate::types::{MemoryHit, MemoryLine, MemoryNote, MemoryOrigin, MemoryOutput, ToolOutput};

pub const DESCRIPTION: &str = "Persistent memory across sessions, kept in collections. `local` is this project's own memory and stays on this machine. A shared collection reaches the projects it shows in and every machine that syncs it. The main session's system prompt lists the collections this session sees, then carries their notes as one-line summaries, oldest first. `view` shows that list and one collection's view as it stands now.

- Caudra saves note names and folders in lowercase. `Ops/Release.md` and `ops/release.md` name the same note.
- Save non-obvious knowledge: gotchas and their fixes, decisions and why, where things live, commands that work.
- Name the `collection` whose description fits the note. Facts true only on this machine stay in `local`, the default.
- When a fact changes, rewrite the existing note under its name instead of adding a near-duplicate. That also brings it back to the recent end of the view.
- Delete only notes that are wrong. Nothing needs pruning: older notes fold into summaries.
- When a view line only mentions what you need, `zoom` into it or `search` before you rely on it.
- Concision comes from dropping facts, never from dropping spaces or running words together. A note that cannot be read costs more than the tokens it saved.";

pub const TOOL_USAGE: &str = "- Proactively save non-obvious project knowledge to **memory**, and rewrite a note under its name when its facts change.";

/// Tools that may edit notes as files without prompting. Notes sit outside
/// the project, where an effectful tool would otherwise always ask on every
/// call.
const FILE_TOOLS: &[&str] = &[
    crate::tools::FILE_WRITE_TOOL_NAME,
    crate::tools::FILE_EDIT_TOOL_NAME,
    crate::tools::FILE_APPLY_PATCH_TOOL_NAME,
];

/// The rules for the folder of the project at `cwd` alone, for a run without
/// global memory in the project's home space.
pub fn local_rules(cwd: &Path) -> Vec<PermissionRule> {
    folder_rules(local_dir(cwd).ok().map(|dir| (dir, Access::Home)))
}

/// The rules for the folders of the `visible` notes.
pub fn permission_rules(visible: &Collections) -> Vec<PermissionRule> {
    folder_rules(
        visible
            .local_folder()
            .into_iter()
            .chain(visible.shared_folders()),
    )
}

/// The rules that let the memory tool work in `folders` without asking, and
/// the file tools in those whose notes the session may change.
fn folder_rules(folders: impl IntoIterator<Item = (PathBuf, Access)>) -> Vec<PermissionRule> {
    folders
        .into_iter()
        .flat_map(|(dir, access)| {
            let scope = format!("{}/**", dir.display());
            let editors = FILE_TOOLS.iter().filter(move |_| access != Access::Read);
            iter::once(&crate::tools::MEMORY_TOOL_NAME)
                .chain(editors)
                .map(move |tool| PermissionRule {
                    tool: ToolKey::Native((*tool).into()),
                    scope: Some(scope.clone()),
                    effect: Effect::Allow,
                })
        })
        .collect()
}

/// The collections an agent of `space` sees at `cwd`.
fn visible(cwd: &Path, space: &SpaceContext) -> Result<Collections, MemoryError> {
    let state = state_of(space)?;
    let local = MemoryStore::for_cwd(&state, cwd)?;
    Ok(Collections::open(&state, cwd, Some(local), space))
}

/// The collections a call of `ctx` works in from `cwd`, as its space sees
/// them now, so it never acts on one the space has lost. A run without
/// shared memory works only in `local`.
pub(crate) fn collections(ctx: &ToolContext, cwd: &Path) -> Result<Collections, MemoryError> {
    let collections = if ctx.is_incognito() {
        Collections::try_open_read_only(&state_of(&ctx.space)?, cwd, &ctx.space)?
    } else {
        visible(cwd, &ctx.space)?
    };
    Ok(if ctx.config.no_global_memory {
        collections.without_shared()
    } else {
        collections
    })
}

fn state_of(space: &SpaceContext) -> Result<StateDir, MemoryError> {
    match space.state_dir() {
        Some(state) => Ok(state.clone()),
        None => Ok(StateDir::resolve()?),
    }
}

const COMMANDS: &[&str] = &["view", "zoom", "search", "read", "write", "delete"];
const GLOBAL_SCOPE_PREFIX: &str = "global/";
pub(crate) const GLOBAL_WITHHELD: &str =
    "shared memory collections are not available to this run, which writes project instructions";
const NOT_VISIBLE: &str = "is not a collection this session sees; visible:";
const NONE_VISIBLE: &str = "none";
const READ_SHARE: &str = "this session may read the notes of this collection, not change them";
const CATALOG_HEADING: &str = "Collections this session sees:";
const COLLECTION_FOLDER_MISSING: &str = "its folder is missing, so these notes are as last seen";
const PATH_REQUIRED_FOR: &str = "'path' is required for";
const ZOOM_NEEDS_LINE: &str = "'id' and 'n' are required for zoom";
const SEARCH_NEEDS_QUERY: &str = "'query' is required for search";
const SEARCH_NEEDS_WORDS: &str = "'query' has no words to search for";
const WRITE_NEEDS_CONTENT: &str = "'content' is required for write";
const NO_HITS: &str = "No current note holds these words.";
const HIDDEN_ENTRIES: &str =
    "oldest entries are left out until their summaries are written; search finds them.";
const UNCHANGED: &str = "already says this";
const KEPT_VERSIONS: &str = "zoom keeps earlier versions";
const ENTRY_CURRENT: &str = "current";
const REWRITTEN_BY: &str = "rewritten by entry";
const DELETED_BY: &str = "deleted by entry";
const ENTRY_FORGOTTEN: &str = "its text was purged";
const DECISION_TOOL_KEY: &str = "tool";
const EXISTING_NOTE: &str = "existing note";
const EXISTING_NOTES: &str = "existing notes";
/// Most notes a search's omission notice names before it only counts them.
const OMITTED_NAMED: usize = 10;
const OMITTED_ONE: &str = "keyword match the decision engine judged unrelated was left out";
const OMITTED_MANY: &str = "keyword matches the decision engine judged unrelated were left out";
const OMITTED_HINT: &str = "`read` opens any of them by name.";
const DUPLICATE_ADVICE: &str =
    "may cover the same topic: rewrite it under its name instead of keeping a near-duplicate.";
const IN_COLLECTION: &str = " in collection";
const PLACEMENT_LEAD: &str = "The decision engine places this note in";
const PLACEMENT_ADVICE: &str =
    "if that collection's description fits it better, write it there and delete it here.";
const PLACEMENT_REFUSED: &str = "was not written: its collection excludes notes like this one, and the decision engine places it in";
const PLACEMENT_REDIRECT: &str = "Write it there instead.";

static COMMAND_PARAM: ParamSchema = ParamSchema::Enum {
    variants: COMMANDS,
    description: "- `view`: the memory view as it stands now.
- `zoom id n`: line id+n opened into the two lines it was made from; n=1 gives the entry whole.
- `search query`: the current notes holding the query's words, best first.
- `read path`: one note as it stands.
- `write path content`: create a note, or rewrite it whole.
- `delete path`",
};
static PATH_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Relative path, e.g. 'architecture.md'.",
};
static CONTENT_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "The note's whole text.",
};
static QUERY_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "Words to find in the notes' names and text.",
};
static ID_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "The id of line id+n.",
};
static N_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::Integer,
    description: "The n of line id+n: how many entries it covers.",
};
static COLLECTION_PARAM: ParamSchema = ParamSchema::Primitive {
    kind: ParamKind::String,
    description: "The collection to act on, as the system prompt lists it. Defaults to `local`, except that `search` looks in every collection unless this names one.",
};
static PROPERTIES: &[Property] = &[
    ("command", &COMMAND_PARAM, true, &[]),
    ("collection", &COLLECTION_PARAM, false, &[]),
    ("path", &PATH_PARAM, false, &[]),
    ("content", &CONTENT_PARAM, false, &[]),
    ("query", &QUERY_PARAM, false, &[]),
    ("id", &ID_PARAM, false, &[]),
    ("n", &N_PARAM, false, &[]),
];
static SCHEMA: ParamSchema = ParamSchema::Object {
    properties: PROPERTIES,
    description: "",
    reject_unknown: false,
};
static PERMISSION_CONTRACT: LazyLock<String> =
    LazyLock::new(|| super::permission_contract(&MemoryTool, ToolEffect::Mutating));
/// `/context` is measured on every request and would otherwise re-read every
/// note each time; the cache keys on size and mtime, so a note just written
/// is never stale.
static TOKEN_CACHE: LazyLock<Mutex<notes::TokenCache>> = LazyLock::new(Mutex::default);

pub fn permission_contract() -> &'static str {
    &PERMISSION_CONTRACT
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Command {
    View,
    Zoom,
    Search,
    Read,
    Write,
    Delete,
}

impl Command {
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "view" => Some(Self::View),
            "zoom" => Some(Self::Zoom),
            "search" => Some(Self::Search),
            "read" => Some(Self::Read),
            "write" => Some(Self::Write),
            "delete" => Some(Self::Delete),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::View => "view",
            Self::Zoom => "zoom",
            Self::Search => "search",
            Self::Read => "read",
            Self::Write => "write",
            Self::Delete => "delete",
        }
    }

    fn access(self) -> PermissionResourceAccess {
        match self {
            Self::View | Self::Zoom | Self::Search | Self::Read => PermissionResourceAccess::Read,
            Self::Write | Self::Delete => PermissionResourceAccess::Write,
        }
    }

    fn names_note(self) -> bool {
        matches!(self, Self::Read | Self::Write | Self::Delete)
    }
}

pub struct MemoryTool;

impl Tool for MemoryTool {
    fn name(&self) -> &str {
        crate::tools::MEMORY_TOOL_NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        to_json_schema(&SCHEMA)
    }

    fn has_read_only_calls(&self) -> bool {
        true
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        Ok(Box::new(MemoryCall::parse(input)?))
    }
}

fn string_field(input: &Value, name: &str) -> Option<String> {
    input
        .get(name)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryNoteInventory {
    pub name: String,
    pub on_load_tokens: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryInventory {
    /// The project's notes folder, while the session sees it.
    pub directory: Option<PathBuf>,
    pub notes: Vec<MemoryNoteInventory>,
    pub unreadable_files: usize,
}

/// The notes an agent of `space` sees at `cwd`: the project's, then those of
/// every shared collection, named `global/<collection>/<note>`.
pub fn inventory(cwd: &Path, space: &SpaceContext) -> Option<MemoryInventory> {
    Some(inventory_with(&visible(cwd, space).ok()?, &TOKEN_CACHE))
}

fn inventory_with(visible: &Collections, cache: &Mutex<notes::TokenCache>) -> MemoryInventory {
    let mut inventory = MemoryInventory {
        directory: visible.local_folder().map(|(dir, _)| dir),
        notes: Vec::new(),
        unreadable_files: 0,
    };
    for (collection, store) in visible.tagged() {
        let prefix = collection
            .map(|collection| format!("{GLOBAL_SCOPE_PREFIX}{collection}/"))
            .unwrap_or_default();
        let (notes, warnings) = notes::scan(
            &store.source().dir(),
            &mut cache.lock().unwrap_or_else(PoisonError::into_inner),
        );
        inventory.unreadable_files += warnings.len();
        inventory
            .notes
            .extend(notes.into_iter().map(|note| MemoryNoteInventory {
                name: format!("{prefix}{}", note.name),
                on_load_tokens: note.tokens,
            }));
    }
    inventory
}

/// The collection a call acts on.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Place {
    Local,
    Shared(Collection),
}

impl Place {
    fn collection(&self) -> relevance::Place {
        match self {
            Self::Local => None,
            Self::Shared(collection) => Some(collection.clone()),
        }
    }

    fn placement(&self) -> Placement {
        match self {
            Self::Local => Placement::Local,
            Self::Shared(collection) => Placement::Collection(collection.clone()),
        }
    }
}

/// Where a call acts and what else it reads: a search and a duplicate check
/// look across every collection the session sees, and a write asks which of
/// them its note belongs in.
struct Reach {
    place: Place,
    store: Arc<MemoryStore>,
    /// What the session may do with the notes of `store`.
    access: Access,
    visible: Collections,
    /// The project's directory name, as the decision engine reads it.
    project: String,
}

impl Reach {
    /// Every visible collection's store, `local` first.
    fn sources(&self) -> impl Iterator<Item = (relevance::Place, &MemoryStore)> {
        self.visible
            .tagged()
            .map(|(collection, store)| (collection.cloned(), store.as_ref()))
    }
}

struct MemoryCall {
    command: Command,
    /// The visible collection the call names; `local` when unset.
    collection: Option<String>,
    /// The session's directory, taken once a context names it: permission
    /// scoping, mutation targets, and the run itself must agree on whose notes
    /// these are.
    cwd: OnceLock<PathBuf>,
    /// The folder holding the notes the call acts on, once the preflight
    /// found that the session sees them.
    dir: OnceLock<PathBuf>,
    path: Option<String>,
    content: Option<String>,
    query: Option<String>,
    id: Option<u64>,
    n: Option<u64>,
}

/// A call holding what its command needs. Which of the arguments that is
/// depends on the command, which the schema cannot say.
enum Request<'a> {
    View,
    Zoom { id: u64, n: u64 },
    Search(&'a str),
    Read(&'a str),
    Write { path: &'a str, content: &'a str },
    Delete(&'a str),
}

/// What a call answered with. A reading command returns what a card draws; a
/// change returns the receipt for having made it, and the note's file.
enum Answer {
    Found(MemoryOutput),
    Changed { receipt: String, file: PathBuf },
}

impl MemoryCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let input = validate(&SCHEMA, input.clone())?;
        let raw = input
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ParseError::custom("command is required"))?;
        let command = Command::parse(raw).ok_or_else(|| {
            ParseError::custom(format!(
                "unknown command '{raw}'. Valid commands: {}",
                COMMANDS.join(", ")
            ))
        })?;
        Ok(Self {
            command,
            collection: string_field(&input, "collection"),
            cwd: OnceLock::new(),
            dir: OnceLock::new(),
            path: string_field(&input, "path"),
            content: string_field(&input, "content"),
            query: string_field(&input, "query"),
            id: input.get("id").and_then(Value::as_u64),
            n: input.get("n").and_then(Value::as_u64),
        })
    }

    fn request(&self) -> Result<Request<'_>, ToolError> {
        let path = || {
            self.path
                .as_deref()
                .ok_or_else(|| invalid(format!("{PATH_REQUIRED_FOR} {}", self.command.as_str())))
        };
        Ok(match self.command {
            Command::View => Request::View,
            Command::Zoom => {
                let (id, n) = self
                    .id
                    .zip(self.n)
                    .ok_or_else(|| invalid(ZOOM_NEEDS_LINE))?;
                Request::Zoom { id, n }
            }
            Command::Search => {
                let query = self
                    .query
                    .as_deref()
                    .ok_or_else(|| invalid(SEARCH_NEEDS_QUERY))?;
                if terms(query).is_empty() {
                    return Err(invalid(SEARCH_NEEDS_WORDS));
                }
                Request::Search(query)
            }
            Command::Read => Request::Read(path()?),
            Command::Write => Request::Write {
                path: path()?,
                content: self
                    .content
                    .as_deref()
                    .ok_or_else(|| invalid(WRITE_NEEDS_CONTENT))?,
            },
            Command::Delete => Request::Delete(path()?),
        })
    }

    fn cwd(&self, ctx: &ToolContext) -> &Path {
        self.cwd.get_or_init(|| ctx.permissions.project_cwd())
    }

    /// Where the call acts: in the collection it names, which the session
    /// must see, or else in `local`. A search that names none looks in all
    /// of them, so any will do.
    fn reach(&self, ctx: &ToolContext) -> Result<Reach, ToolError> {
        let named = self.collection.as_deref();
        if ctx.config.no_global_memory && named.is_some_and(|name| name != LOCAL) {
            return Err(invalid(GLOBAL_WITHHELD));
        }
        let visible = collections(ctx, self.cwd(ctx))?;
        let anywhere = (self.command == Command::Search)
            .then(|| visible.names().next())
            .flatten();
        let name = named.or(anywhere).unwrap_or(LOCAL);
        let Some((store, access)) = visible.named(name) else {
            let names: Vec<&str> = visible.names().collect();
            let names = if names.is_empty() {
                NONE_VISIBLE.to_owned()
            } else {
                names.join(", ")
            };
            return Err(invalid(format!("`{name}` {NOT_VISIBLE} {names}")));
        };
        Ok(Reach {
            place: Collection::from_scope(store.scope()).map_or(Place::Local, Place::Shared),
            store: Arc::clone(store),
            access,
            project: state_root(self.cwd(ctx))
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            visible,
        })
    }

    /// Reconciles first, so the call sees notes edited outside the tool. A
    /// failed reconcile only means those edits arrive later. `judge` ranks a
    /// search and checks a new note for near-duplicates while those features
    /// are on.
    async fn answer(
        &self,
        reach: &Reach,
        request: Request<'_>,
        caller: &Caller,
        judge: Option<&Judge>,
        rows: Option<&NoteSink>,
    ) -> Result<Answer, ToolError> {
        if self.command.access() == PermissionResourceAccess::Write && reach.access == Access::Read
        {
            return Err(ToolError::new(ToolFailure::Denied, READ_SHARE));
        }
        let store = reach.store.as_ref();
        if let Err(error) = store.reconcile() {
            warn!(
                scope = store.scope(),
                command = self.command.as_str(),
                %error,
                "memory notes not reconciled before a call"
            );
        }
        match request {
            Request::View => view(reach).map(Answer::Found),
            Request::Zoom { id, n } => zoom(store, id, n, caller).map(Answer::Found),
            Request::Search(query) => {
                let sources: Vec<(relevance::Place, &MemoryStore)> = match self.collection {
                    Some(_) => Vec::from([(reach.place.collection(), store)]),
                    None => reach.sources().collect(),
                };
                Ok(Answer::Found(search(&sources, query, judge, rows).await))
            }
            Request::Read(path) => read(store, path, caller).map(Answer::Found),
            Request::Write { path, content } => {
                write(reach, path, content, caller, judge, rows).await
            }
            Request::Delete(path) => delete(store, path, &caller.origin),
        }
    }

    /// A reading call is drawn from its structure, and the model reads the one
    /// rendering of it that fits the context window. A change replies with its
    /// receipt; a write draws the note it stored, which the model already has.
    fn reply(&self, answer: Result<Answer, ToolError>) -> ToolExecResult {
        let (receipt, file) = match answer {
            Err(error) => return ToolExecResult::failed(error.failure, format!("error: {error}")),
            Ok(Answer::Found(output)) => {
                let text = capped_model_text(&output);
                return ToolExecResult::from(Ok(ToolOutput::Memory(output)))
                    .with_model_output(Some(text));
            }
            Ok(Answer::Changed { receipt, file }) => (receipt, file),
        };
        let note = (self.command == Command::Write)
            .then_some(self.content.as_deref())
            .flatten()
            .filter(|content| !content.trim().is_empty());
        // Notes live outside the project, where no watch sees them change, so
        // the host learns of the change from the result.
        let changed = Some(file.to_string_lossy().into_owned());
        match note {
            Some(note) => ToolExecResult::from(Ok(ToolOutput::Markdown(note.into())))
                .with_model_output(Some(receipt)),
            None => ToolExecResult::from(Ok(ToolOutput::Markdown(receipt.into()))),
        }
        .with_written_path(changed)
    }

    /// What the call acts on, as its header names it.
    fn subject(&self) -> Option<String> {
        match self.command {
            Command::View => None,
            Command::Zoom => self.id.zip(self.n).map(|(id, n)| format!("{id}+{n}")),
            Command::Search => self.query.clone(),
            Command::Read | Command::Write | Command::Delete => self.path.clone(),
        }
    }

    /// The file of the note the call names, for the commands that name one.
    fn note_file(&self, dir: &Path) -> Option<PathBuf> {
        let path = self.path.as_deref().filter(|_| self.command.names_note())?;
        Some(dir.join(note_name(path).ok()?))
    }
}

impl ToolInvocation for MemoryCall {
    fn start_header(&self, _root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(match self.subject() {
            Some(subject) => format!("{} {subject}", self.command.as_str()),
            None => self.command.as_str().to_owned(),
        }))
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        Box::pin(async move {
            let dir = self.dir.get()?;
            // A call naming a note approves that file; the rest read the whole
            // directory.
            let scope = self.note_file(dir).unwrap_or_else(|| dir.join("**"));
            Some(PermissionScopes {
                scopes: vec![scope.to_string_lossy().into_owned()],
                force_prompt: false,
                plan_scoped: false,
            })
        })
    }

    /// Refuses a collection the session does not see before anyone is asked
    /// to allow the call. An approval can take a while, so the run looks again.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            let reach = self.reach(ctx)?;
            self.dir.get_or_init(|| reach.store.source().dir());
            Ok(None)
        })
    }

    /// Reading the memory is a read; only the two commands that change a note
    /// carry the registered mutating effect.
    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        match self.command {
            Command::View | Command::Zoom | Command::Search | Command::Read => ToolEffect::ReadOnly,
            Command::Write | Command::Delete => registered,
        }
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        if self.command.access() == PermissionResourceAccess::Read {
            return Vec::new();
        }
        self.dir
            .get()
            .and_then(|dir| self.note_file(dir))
            .into_iter()
            .collect()
    }

    /// Notes are Caudra's own state, which no session's file revert covers.
    fn record_scope(&self, _ctx: &ToolContext, _root: &Path) -> Option<RecordScope> {
        None
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let answer = match self
                .request()
                .and_then(|request| Ok((request, self.reach(ctx)?)))
            {
                Ok((request, reach)) => {
                    let judge = judge(ctx);
                    let rows = ctx.note_sink();
                    self.answer(
                        &reach,
                        request,
                        &Caller::of(ctx),
                        judge.as_ref(),
                        rows.as_ref(),
                    )
                    .await
                }
                Err(error) => Err(error),
            };
            self.reply(answer)
        })
    }
}

fn judge(ctx: &ToolContext) -> Option<Judge> {
    Some(Judge {
        decisions: ctx.permissions.decisions()?,
        context: ctx
            .permissions
            .decision_context(json!({DECISION_TOOL_KEY: crate::tools::MEMORY_TOOL_NAME})),
        permissions: Some(Arc::clone(&ctx.permissions)),
        cancel: ctx.cancel.clone(),
    })
}

fn entry_origin(ctx: &ToolContext) -> EntryOrigin {
    ctx.session_id.as_ref().map_or(EntryOrigin::External, |id| {
        EntryOrigin::Session(id.as_str().to_owned())
    })
}

/// Who a call acts for: the origin its changes record, the model and the
/// call a write cites, and the session whose reads count once.
struct Caller {
    origin: EntryOrigin,
    provenance: Provenance,
}

impl Caller {
    fn of(ctx: &ToolContext) -> Self {
        Self {
            origin: entry_origin(ctx),
            provenance: Provenance {
                model: Some(ctx.model.spec()),
                evidence: ctx.call_ref.iter().map(ToString::to_string).collect(),
            },
        }
    }

    /// Counts the session reading the live note `name`. A failed count
    /// never fails the read.
    fn read(&self, store: &MemoryStore, name: &str) {
        let EntryOrigin::Session(session) = &self.origin else {
            return;
        };
        if let Err(error) = store.count_read(name, session) {
            warn!(scope = store.scope(), note = %name, %error, "memory read not counted");
        }
    }
}

/// The collections `reach` sees, one row each, for a `view`. `None` while
/// it sees only `local`.
fn catalog(reach: &Reach) -> Option<String> {
    reach.visible.shared().next()?;
    Some(
        iter::once(CATALOG_HEADING.to_owned())
            .chain(reach.visible.catalog(CATALOG))
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

fn view(reach: &Reach) -> Result<MemoryOutput, ToolError> {
    let store = reach.store.as_ref();
    let block = store.view()?;
    let mut notices: Vec<String> = catalog(reach).into_iter().collect();
    if !store.available() {
        notices.push(format!("{}: {COLLECTION_FOLDER_MISSING}.", store.scope()));
    }
    if block.hidden > 0 {
        notices.push(format!("The {} {HIDDEN_ENTRIES}", block.hidden));
    } else if block.lines.is_empty() {
        notices.push(notes::NO_MEMORIES.to_owned());
    }
    Ok(MemoryOutput::Lines {
        heading: view_heading(block.through(), block.lines.len()),
        lines: block
            .lines
            .iter()
            .map(|line| memory_line(&line.part, &line.text, line.pending()))
            .collect(),
        notices,
    })
}

/// `548 entries in 72 lines, oldest first:`.
fn view_heading(entries: u64, lines: usize) -> String {
    let entries = match entries {
        1 => "1 entry".to_owned(),
        entries => format!("{entries} entries"),
    };
    let lines = match lines {
        1 => "1 line".to_owned(),
        lines => format!("{lines} lines"),
    };
    format!("{entries} in {lines}, oldest first:")
}

/// The two lines `id+n` was made from, or for `n` = 1 the entry whole and
/// what became of it.
fn zoom(store: &MemoryStore, id: u64, n: u64, caller: &Caller) -> Result<MemoryOutput, ToolError> {
    let entries = store
        .journal()
        .len(store.scope())
        .map_err(MemoryError::from)?;
    let part = tree::zoom(id, n, entries).map_err(|error| invalid(error.to_string()))?;
    let Some(children) = part.children() else {
        return entry(store, id, caller);
    };
    let tree = store.load()?.tree;
    Ok(MemoryOutput::Lines {
        heading: format!("{part} was made from:"),
        lines: children
            .iter()
            .map(|child| memory_line(child, &tree.line(child), !tree.is_built(child)))
            .collect(),
        notices: Vec::new(),
    })
}

/// The entry whole. Reading a note's current version counts as reading the
/// note.
fn entry(store: &MemoryStore, seq: u64, caller: &Caller) -> Result<MemoryOutput, ToolError> {
    let scope = store.scope();
    let (entry, later) = store
        .journal()
        .read(|journal| Ok((journal.entry(scope, seq)?, journal.entries(scope, seq + 1)?)))
        .map_err(MemoryError::from)?;
    let entry = entry.ok_or_else(|| {
        ToolError::new(ToolFailure::NotFound, format!("entry {seq} does not exist"))
    })?;
    let status = status(&entry.meta, &later);
    if status == EntryStatus::Current && entry.meta.kind == EntryKind::Note {
        caller.read(store, &entry.meta.name);
    }
    let notice = status_notice(&entry.meta, status);
    Ok(MemoryOutput::Notes {
        directory: Some(directory(store)),
        notes: Vec::from([memory_note(store, &entry.meta.name, entry.body)]),
        notices: Vec::from([notice]),
    })
}

/// What became of the entry, told by the later entries of the same name.
fn status(meta: &EntryMeta, later: &[EntryMeta]) -> EntryStatus {
    if meta.forgotten {
        return EntryStatus::Forgotten;
    }
    match later.iter().find(|next| next.name == meta.name) {
        None => EntryStatus::Current,
        Some(next) => match next.kind {
            EntryKind::Note => EntryStatus::Rewritten(next.seq),
            EntryKind::Delete => EntryStatus::Deleted(next.seq),
        },
    }
}

/// `Entry 12, note ci.md: rewritten by entry 40.`
fn status_notice(meta: &EntryMeta, status: EntryStatus) -> String {
    let status = match status {
        EntryStatus::Current => ENTRY_CURRENT.to_owned(),
        EntryStatus::Rewritten(seq) => format!("{REWRITTEN_BY} {seq}"),
        EntryStatus::Deleted(seq) => format!("{DELETED_BY} {seq}"),
        EntryStatus::Forgotten => ENTRY_FORGOTTEN.to_owned(),
    };
    format!(
        "Entry {}, {} {}: {status}.",
        meta.seq,
        leaf_kind(meta).as_str(),
        meta.name
    )
}

/// The keyword matches across `sources`, or with search ranking on, those
/// the decision engine judged relevant, best first, naming the ones it left
/// out. A shared collection's hit names its collection.
async fn search(
    sources: &[(relevance::Place, &MemoryStore)],
    query: &str,
    judge: Option<&Judge>,
    rows: Option<&NoteSink>,
) -> MemoryOutput {
    let (places, pool): (Vec<relevance::Place>, Vec<Candidate>) =
        relevance::search_pool(sources.iter().cloned(), query)
            .into_iter()
            .unzip();
    let (shown, omitted) = match judge.filter(|judge| judge.enabled(&DecisionFeature::MemorySearch))
    {
        Some(judge) => ranked_search(&pool, query, judge, rows).await,
        None => ((0..pool.len().min(MAX_HITS)).collect(), Vec::new()),
    };
    let hits: Vec<MemoryHit> = shown
        .into_iter()
        .map(|index| memory_hit(sources, &places[index], &pool[index].hit))
        .collect();
    let omitted: Vec<String> = omitted
        .into_iter()
        .map(|index| format!("{}{}", pool[index].hit.name, in_collection(&places[index])))
        .collect();
    let mut notices = match (omitted.is_empty(), hits.is_empty()) {
        (false, _) => Vec::from([omitted_notice(&omitted)]),
        (true, true) => Vec::from([NO_HITS.to_owned()]),
        (true, false) => Vec::new(),
    };
    if hits.iter().any(|hit| hit.collection.is_some()) {
        notices.push(COLLECTION_READ_HINT.to_owned());
    }
    MemoryOutput::Hits {
        query: query.to_owned(),
        hits,
        notices,
    }
}

/// Where in `pool` the hits to show are, and the keyword matches judged
/// unrelated. Without an answer, the keyword order's first hits and no
/// omissions.
async fn ranked_search(
    pool: &[Candidate],
    query: &str,
    judge: &Judge,
    rows: Option<&NoteSink>,
) -> (Vec<usize>, Vec<usize>) {
    let pending = begin(rows, judge, DecisionFeature::MemorySearch);
    let (ranking, note) = relevance::rank_search(judge, query, pool).await;
    pending.settle(note);
    match ranking {
        Some(ranking) => (
            ranking.kept.into_iter().take(MAX_HITS).collect(),
            ranking.omitted,
        ),
        None => ((0..pool.len().min(MAX_HITS)).collect(), Vec::new()),
    }
}

fn memory_hit(
    sources: &[(relevance::Place, &MemoryStore)],
    place: &relevance::Place,
    hit: &Hit,
) -> MemoryHit {
    let path = sources
        .iter()
        .find(|(source, _)| source == place)
        .map(|(_, store)| local_file(store, &hit.name).to_string_lossy().into_owned());
    MemoryHit {
        seq: hit.seq,
        name: hit.name.clone(),
        heading: hit.heading.clone(),
        line: hit.line.clone(),
        path,
        collection: place.as_ref().map(Collection::to_string),
    }
}

/// ` in collection `work`` for a shared collection's note, nothing for the
/// project's.
fn in_collection(place: &relevance::Place) -> String {
    place
        .as_ref()
        .map(|collection| format!("{IN_COLLECTION} `{collection}`"))
        .unwrap_or_default()
}

/// `3 keyword matches … were left out: a.md, b.md, c.md.`, naming at most
/// [`OMITTED_NAMED`] of them.
fn omitted_notice(names: &[String]) -> String {
    let phrase = match names.len() {
        1 => OMITTED_ONE,
        _ => OMITTED_MANY,
    };
    let listed = names
        .iter()
        .take(OMITTED_NAMED)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let more = match names.len().saturating_sub(OMITTED_NAMED) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    format!("{} {phrase}: {listed}{more}. {OMITTED_HINT}", names.len())
}

fn read(store: &MemoryStore, path: &str, caller: &Caller) -> Result<MemoryOutput, ToolError> {
    let name = note_name(path)?;
    let entry = store
        .journal()
        .live(store.scope(), &name)
        .map_err(MemoryError::from)?
        .ok_or_else(|| missing(&name))?;
    caller.read(store, &name);
    Ok(MemoryOutput::Notes {
        directory: Some(directory(store)),
        notes: Vec::from([memory_note(store, &name, entry.body)]),
        notices: Vec::new(),
    })
}

/// Writes the note into `reach`'s collection. With placement on, the
/// decision engine judges which visible collection the note belongs in: a
/// better fit is named after the receipt, or under `enforce`, a write the
/// collection's `excludes` covers is refused. A note under a new name, with
/// duplicate advice on, has the existing notes of every visible collection
/// the engine judged to cover its topic named after the receipt.
async fn write(
    reach: &Reach,
    path: &str,
    content: &str,
    caller: &Caller,
    judge: Option<&Judge>,
    rows: Option<&NoteSink>,
) -> Result<Answer, ToolError> {
    let store = reach.store.as_ref();
    if let Some(error) = notes::write_size_error(content) {
        return Err(invalid(error));
    }
    let name = note_name(path)?;
    let verdict = match judge.filter(|judge| judge.enabled(&DecisionFeature::MemoryPlacement)) {
        Some(judge) => placement(reach, judge, &name, content).await,
        None => None,
    };
    if let Some(Verdict::Refuse(advice)) = &verdict {
        return Err(invalid(format!(
            "{name} {PLACEMENT_REFUSED} {}. {PLACEMENT_REDIRECT}",
            placed(advice)
        )));
    }
    let judge = judge.filter(|judge| {
        judge.enabled(&DecisionFeature::MemoryDuplicates)
            && matches!(store.journal().live(store.scope(), &name), Ok(None))
    });
    let written = store.write_with(&name, content, &caller.origin, caller.provenance.clone())?;
    let mut receipt = match written {
        Some(seq) => format!("wrote {name} (entry {seq})"),
        None => format!("{name} {UNCHANGED}"),
    };
    if let Some(Verdict::Suggest(advice)) = &verdict {
        receipt.push_str(&format!(
            "\n{PLACEMENT_LEAD} {}: {PLACEMENT_ADVICE}",
            placed(advice)
        ));
    }
    if let Some(judge) = judge {
        receipt.push_str(&duplicates(reach, judge, &name, content, rows).await);
    }
    Ok(Answer::Changed {
        receipt,
        file: local_file(store, &name),
    })
}

async fn placement(reach: &Reach, judge: &Judge, name: &str, content: &str) -> Option<Verdict> {
    let current = reach.place.placement();
    let note = PlacedNote {
        project: &reach.project,
        current: &current,
        name,
        text: content,
    };
    let choices = reach.visible.choices();
    memory_placement::judge_write(&judge.decisions, &note, &choices, &judge.context).await
}

/// `collection `local` (0.93)`.
fn placed(advice: &PlacementAdvice) -> String {
    format!("{} ({:.2})", advice.placement.label(), advice.confidence)
}

/// One line per existing note the engine judged to cover the same topic, in
/// any visible collection, and a row naming them.
async fn duplicates(
    reach: &Reach,
    judge: &Judge,
    name: &str,
    content: &str,
    rows: Option<&NoteSink>,
) -> String {
    let here = reach.place.collection();
    let (places, notes): (Vec<relevance::Place>, Vec<Candidate>) =
        relevance::duplicate_pool(reach.sources(), &here, name, content)
            .into_iter()
            .unzip();
    let pending = begin(rows, judge, DecisionFeature::MemoryDuplicates);
    let advice = match relevance::duplicate_advice(judge, name, content, &notes).await {
        Ok(advice) => advice,
        Err(note) => {
            pending.settle(note);
            return String::new();
        }
    };
    if advice.advised.is_empty() {
        return String::new();
    }
    let acted = format!(
        "named {} on the same topic",
        counted(advice.advised.len(), EXISTING_NOTE, EXISTING_NOTES)
    );
    pending.emit(advice.note(DecisionFeature::MemoryDuplicates, &acted, &notes));
    if !advice.applied() {
        return String::new();
    }
    let advised = advice
        .advised
        .iter()
        .map(|index| {
            let elsewhere = match &places[*index] {
                place if *place == here => String::new(),
                None => format!("{IN_COLLECTION} `{LOCAL}`"),
                place => in_collection(place),
            };
            format!(
                "\n`{}`{elsewhere} {DUPLICATE_ADVICE}",
                notes[*index].hit.name
            )
        })
        .collect();
    advice.record();
    advised
}

fn begin(rows: Option<&NoteSink>, judge: &Judge, feature: DecisionFeature) -> PendingNote {
    match rows {
        Some(rows) => rows.begin(&judge.decisions, feature),
        None => PendingNote::unanchored(feature),
    }
}

fn delete(store: &MemoryStore, path: &str, origin: &EntryOrigin) -> Result<Answer, ToolError> {
    let name = note_name(path)?;
    let receipt = match store.delete(&name, origin) {
        Ok(Some(seq)) => format!("deleted {name} (entry {seq}; {KEPT_VERSIONS})"),
        Ok(None) => format!("deleted {name}"),
        Err(error) if not_found(&error) => return Err(missing(&name)),
        Err(error) => return Err(error.into()),
    };
    Ok(Answer::Changed {
        receipt,
        file: local_file(store, &name),
    })
}

fn not_found(error: &MemoryError) -> bool {
    matches!(
        error,
        MemoryError::Io(error) | MemoryError::Journal(MemoryJournalError::Io(error))
            if error.kind() == io::ErrorKind::NotFound
    )
}

/// The notes directory, which a reader can edit notes in.
fn directory(store: &MemoryStore) -> String {
    store.source().dir().display().to_string()
}

fn local_file(store: &MemoryStore, name: &str) -> PathBuf {
    store.source().dir().join(name)
}

/// A note as the card and the model both read it, named by its file.
fn memory_note(store: &MemoryStore, name: &str, body: String) -> MemoryNote {
    MemoryNote {
        name: name.to_owned(),
        tokens: estimate_tokens(&body),
        tags: Vec::new(),
        origin: MemoryOrigin::File {
            path: local_file(store, name).to_string_lossy().into_owned(),
        },
        body,
    }
}

fn memory_line(part: &Part, text: &str, pending: bool) -> MemoryLine {
    MemoryLine {
        id: part.start(),
        count: part.count(),
        text: text.replace(['\n', '\r'], " "),
        pending,
    }
}

/// How much of an answer the model is charged for. The card draws from the
/// structure and has its own row budget, so the byte cap is only ever about
/// what a result costs the context window.
fn capped_model_text(output: &MemoryOutput) -> String {
    let hint = match output {
        MemoryOutput::Notes { .. } => notes::CAP_HINT_REWRITE,
        MemoryOutput::Lines { .. } | MemoryOutput::Hits { .. } | MemoryOutput::Index { .. } => {
            notes::CAP_HINT_ZOOM
        }
    };
    notes::cap(output.as_display_text(), hint)
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message)
}

fn missing(name: &str) -> ToolError {
    ToolError::new(ToolFailure::NotFound, format!("'{name}' does not exist"))
}

impl From<MemoryError> for ToolError {
    fn from(error: MemoryError) -> Self {
        let failure = match &error {
            MemoryError::InvalidName { .. }
            | MemoryError::TooLarge { .. }
            | MemoryError::Journal(MemoryJournalError::TooLarge { .. }) => {
                ToolFailure::InvalidInput
            }
            MemoryError::Io(error) | MemoryError::Journal(MemoryJournalError::Io(error)) => {
                ToolFailure::from(error)
            }
            MemoryError::State(_)
            | MemoryError::Journal(_)
            | MemoryError::Collections(_)
            | MemoryError::Unavailable(_) => ToolFailure::Other,
        };
        Self::new(failure, error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::Ordering;

    use caudra_config::decisions::FeatureMode;
    use caudra_storage::decision_log::DecisionEffect;
    use caudra_storage::history_search::{HistoryRef, HistoryStream};
    use caudra_storage::id::{ItemId, SessionRef, SpaceId};
    use caudra_storage::memory_collections::{
        CollectionDraft, CollectionStoreError, CreatedBy, DEFAULT_COLLECTION,
    };
    use caudra_storage::memory_journal::MemoryJournal;
    use caudra_storage::project_registry::DecidedBy;
    use caudra_storage::spaces::{GENERAL, ItemKind};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::decisions::memory_placement::tests::{PlacementEngine, SURE, UNSURE};
    use crate::decisions::{DecisionNote, ENGINE_UNREACHABLE, NoteAnchor, NoteOutcome};
    use crate::memory::collections::tests::everywhere_in;
    use crate::memory::relevance::tests::{
        NoteEngine, RELATED, RELEVANT, assert_effects, note_judge,
    };
    use crate::memory::store::{NAME_TRAVERSAL, Source, collection_dir};
    use crate::memory::tree::{NODE, PENDING, VIEW, ZoomError};
    use crate::permissions::{PermissionExecutorKind, PermissionSubject};
    use crate::spaces::tests::Fixture as Spaces;
    use crate::tools::MEMORY_TOOL_NAME;
    use crate::tools::TEST_ROOT;
    use crate::tools::native::OWNER;
    use crate::tools::native::tests::tempdir;
    use crate::tools::registry::ToolRegistry;
    use crate::tools::test_support::{stub_ctx, stub_ctx_in};
    use crate::types::MEMORY_DIRECTORY_LABEL;
    use crate::{AgentEvent, AgentMode, CancelToken, EventSender};

    const REGISTERED_EFFECT: ToolEffect = ToolEffect::Mutating;
    const SCOPE: &str = "projects/test";
    const MEMORIES: &str = "memories";
    const SESSION: &str = "session-a";
    const NOTE: &str = "a.md";
    const OTHER: &str = "b.md";
    const BODY: &str = "# Alpha\nfirst body";
    const EDITED: &str = "# Alpha\nedited body";
    const NOTE_BODY: &str = "# Session picker\n\nThe picker merges **two** sources.";
    const FOUND_MSG: &str = "a reading command answers with what a card draws";
    const BODY_MSG: &str = "the reader sees the note, the model sees the receipt";
    const CHANGED_NOTE_MSG: &str = "a local change names its note, and nothing else names one";
    const INCOHERENT_MSG: &str = "a call missing what its command needs must not run";
    const RECEIPT_MSG: &str = "a write answers with its receipt";
    const FLAKY_TESTS: &str = "flaky-tests.md";
    const CI: &str = "ci.md";
    const RELEASE: &str = "release.md";
    const FLAKY_QUERY: &str = "flaky";
    const TAGS: &str = "tags.md";
    const FONTS: &str = "fonts.md";
    const RELEASE_NOTE: &str = "# Release\nTags are signed with the release key.";
    const FONTS_NOTE: &str = "# Fonts\nThe release key signs two fonts.";
    const TAGS_NOTE: &str = "# Tags\nRelease tags are signed with the key.";
    const TAGS_REWRITE: &str = "# Tags\nRelease tags are signed before publishing.";
    const CALL_ID: &str = "toolu_memory";
    const SECRET: &str = "do-not-send-this-value";
    const SEARCH_ROW: &str = "ranked 3 keyword matches; left out 1 judged unrelated";
    const DUPLICATE_ROW: &str = "named 1 existing note on the same topic";
    const SHADOW_DUPLICATE_ROW: &str = "would have named 1 existing note on the same topic";
    const DUPLICATE_LINE: &str = "0.95  0+1 release.md  named";
    const WORK_COLLECTION: &str = "work";
    const HIDDEN_COLLECTION: &str = "hidden";
    const SENSITIVE_COLLECTION: &str = "sensitive";
    const INVISIBLE_MSG: &str = "a collection the project cannot see must get no rule";
    const AUTHOR_MODEL: &str = "anthropic/claude-test";
    const CALL_REF: &str = "session-a/call-item";
    const READ_ONCE_MSG: &str = "a session's reads of one note count once";
    const PROJECT: &str = "caudra";
    const CWD: &str = "/checkout";
    const WORK_EXCLUDES: &str = "Anything about one project's code";
    const SHARED_FLAKY: &str = "flaky-hosts.md";
    const SHARED_FLAKY_NOTE: &str = "# Flaky hosts\nThe flaky runner reboots nightly.";

    struct Fixture {
        state: TempDir,
        dir: PathBuf,
        store: Arc<MemoryStore>,
    }

    /// A store on a temporary state directory, which is the only way to run a
    /// command without touching the developer's real notes.
    fn fixture() -> Fixture {
        let state = tempdir();
        let dir = state.path().join(MEMORIES);
        let store = MemoryStore::open(
            &StateDir::from_path(state.path().to_path_buf()),
            SCOPE.to_owned(),
            Source::Local(dir.clone()),
        )
        .unwrap();
        Fixture {
            state,
            dir,
            store: Arc::new(store),
        }
    }

    impl Fixture {
        fn state_dir(&self) -> StateDir {
            StateDir::from_path(self.state.path().to_path_buf())
        }

        /// The project's own collection, seeing nothing else.
        fn reach(&self) -> Reach {
            Reach {
                place: Place::Local,
                store: Arc::clone(&self.store),
                access: Access::Home,
                visible: Collections::local_only(Arc::clone(&self.store)),
                project: PROJECT.to_owned(),
            }
        }

        /// `place` in this state, seeing the shared collections every project
        /// sees beside `local`.
        fn shared_reach(&self, place: Place) -> Reach {
            let state = self.state_dir();
            let store = match &place {
                Place::Local => Arc::clone(&self.store),
                Place::Shared(collection) => MemoryStore::global(&state, collection).unwrap(),
            };
            Reach {
                place,
                store,
                access: Access::Home,
                visible: Collections::open(
                    &state,
                    Path::new(CWD),
                    Some(Arc::clone(&self.store)),
                    &SpaceContext::detached(),
                ),
                project: PROJECT.to_owned(),
            }
        }

        fn shared_store(&self, name: &str) -> Arc<MemoryStore> {
            MemoryStore::global(&self.state_dir(), &Collection::new(name).unwrap()).unwrap()
        }

        fn reached(
            &self,
            reach: &Reach,
            input: Value,
            judge: Option<&Judge>,
        ) -> Result<Answer, ToolError> {
            let call = call(input);
            call.request().and_then(|request| {
                smol::block_on(call.answer(reach, request, &caller(), judge, None))
            })
        }

        fn answer(&self, input: Value) -> Result<Answer, ToolError> {
            self.judged(input, None)
        }

        fn judged(&self, input: Value, judge: Option<&Judge>) -> Result<Answer, ToolError> {
            self.noted(input, judge).0
        }

        /// The answer, and the rows placed after the call's card.
        fn noted(
            &self,
            input: Value,
            judge: Option<&Judge>,
        ) -> (Result<Answer, ToolError>, Vec<DecisionNote>) {
            let (tx, rx) = flume::unbounded();
            let rows = NoteSink::new(EventSender::new(tx, 0), NoteAnchor::Tool(CALL_ID.into()));
            let call = call(input);
            let answer = call.request().and_then(|request| {
                smol::block_on(call.answer(&self.reach(), request, &caller(), judge, Some(&rows)))
            });
            let notes = rx
                .try_iter()
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::Decision(note) => Some(*note),
                    _ => None,
                })
                .collect();
            (answer, notes)
        }

        /// What the model reads: a reading command's one rendering, or a
        /// change's receipt.
        fn text(&self, input: Value) -> Result<String, ToolError> {
            self.answer(input).map(|answer| match answer {
                Answer::Found(output) => capped_model_text(&output),
                Answer::Changed { receipt, .. } => receipt,
            })
        }

        fn found(&self, input: Value) -> MemoryOutput {
            match self.answer(input) {
                Ok(Answer::Found(output)) => output,
                Ok(Answer::Changed { receipt, .. }) => panic!("{FOUND_MSG}, got {receipt}"),
                Err(error) => panic!("{FOUND_MSG}, got {error}"),
            }
        }

        fn execute(&self, input: Value) -> ToolExecResult {
            let call = call(input);
            call.reply(call.request().and_then(|request| {
                smol::block_on(call.answer(&self.reach(), request, &caller(), None, None))
            }))
        }

        fn write(&self, name: &str, content: &str) {
            self.text(write_input(name, content)).unwrap();
        }

        fn put(&self, name: &str, content: &str) {
            fs::create_dir_all(&self.dir).unwrap();
            fs::write(self.dir.join(name), content).unwrap();
        }
    }

    fn session() -> EntryOrigin {
        EntryOrigin::Session(SESSION.to_owned())
    }

    fn provenance() -> Provenance {
        Provenance {
            model: Some(AUTHOR_MODEL.to_owned()),
            evidence: vec![CALL_REF.to_owned()],
        }
    }

    fn caller() -> Caller {
        Caller {
            origin: session(),
            provenance: provenance(),
        }
    }

    fn call(input: Value) -> MemoryCall {
        MemoryCall::parse(&input).expect("valid input")
    }

    fn call_at(input: Value, cwd: &Path) -> MemoryCall {
        let call = call(input);
        call.cwd.set(cwd.to_path_buf()).unwrap();
        call
    }

    /// A call from `cwd` whose preflight passed.
    fn checked(input: Value, cwd: &Path, ctx: &ToolContext) -> MemoryCall {
        let call = call_at(input, cwd);
        smol::block_on(call.preflight(ctx)).unwrap();
        call
    }

    fn write_input(path: &str, content: &str) -> Value {
        json!({ "command": "write", "path": path, "content": content })
    }

    fn zoom_input(id: u64, n: u64) -> Value {
        json!({ "command": "zoom", "id": id, "n": n })
    }

    fn markdown(result: ToolExecResult) -> String {
        match result.output.expect("a call that succeeded") {
            ToolOutput::Markdown(text) => text.text,
            other => panic!("{BODY_MSG}, got {other:?}"),
        }
    }

    #[test_case(NOTE ; "canonical")]
    #[test_case("A.MD" ; "uppercase")]
    fn a_write_and_a_delete_name_the_entries_they_made(path: &str) {
        let notes = fixture();

        assert_eq!(
            notes.text(write_input(path, BODY)).unwrap(),
            format!("wrote {NOTE} (entry 0)")
        );
        assert_eq!(fs::read_to_string(notes.dir.join(NOTE)).unwrap(), BODY);
        assert_eq!(
            notes
                .text(json!({ "command": "delete", "path": path }))
                .unwrap(),
            format!("deleted {NOTE} (entry 1; {KEPT_VERSIONS})")
        );
        assert!(!notes.dir.join(NOTE).exists());
    }

    #[test]
    fn rewriting_a_note_with_its_own_text_adds_no_entry() {
        let notes = fixture();
        notes.write(NOTE, BODY);

        assert_eq!(
            notes.text(write_input(NOTE, BODY)).unwrap(),
            format!("{NOTE} {UNCHANGED}")
        );
        assert_eq!(notes.store.journal().len(SCOPE).unwrap(), 1);
    }

    #[test]
    fn a_change_is_recorded_as_the_calling_sessions() {
        let mut ctx = stub_ctx(&AgentMode::Build);
        assert_eq!(entry_origin(&ctx), EntryOrigin::External);

        let session = SessionRef::generate();
        let expected = EntryOrigin::Session(session.as_str().to_owned());
        ctx.session_id = Some(session);

        assert_eq!(entry_origin(&ctx), expected);
    }

    #[test]
    fn a_write_cites_the_calling_model_and_its_own_call() {
        let mut ctx = stub_ctx(&AgentMode::Build);
        let session = SessionRef::generate();
        let reference = HistoryRef {
            session: session.id(),
            stream: HistoryStream::Main,
            item: ItemId::generate(),
        };
        ctx.session_id = Some(session);
        ctx.call_ref = Some(reference.clone());

        let caller = Caller::of(&ctx);

        assert_eq!(
            caller.provenance,
            Provenance {
                model: Some(ctx.model.spec()),
                evidence: vec![reference.to_string()],
            }
        );
        let notes = fixture();
        notes.write(NOTE, BODY);
        let entry = notes.store.journal().live(SCOPE, NOTE).unwrap().unwrap();
        assert_eq!(entry.meta.provenance, provenance());
    }

    #[test]
    fn reads_and_whole_entry_zooms_count_once_per_session() {
        let notes = fixture();
        notes.write(NOTE, BODY);
        notes.write(OTHER, BODY);
        notes.write(OTHER, EDITED);

        notes.found(json!({ "command": "read", "path": NOTE }));
        notes.found(json!({ "command": "read", "path": NOTE }));
        notes.found(zoom_input(0, 1));
        notes.found(zoom_input(1, 1));

        let accesses = notes.store.accesses().unwrap();
        assert_eq!(accesses[NOTE].read, 1, "{READ_ONCE_MSG}");
        assert!(!accesses.contains_key(OTHER));
        notes.found(zoom_input(2, 1));
        assert_eq!(notes.store.accesses().unwrap()[OTHER].read, 1);
    }

    /// A note edited outside the tool is an entry before the call reads, and
    /// reads back as the journal keeps it: without the tags earlier releases
    /// kept in frontmatter.
    #[test]
    fn a_read_returns_a_note_edited_elsewhere_without_its_frontmatter() {
        let notes = fixture();
        notes.put(NOTE, &format!("---\ntags: [ui]\n---\n{NOTE_BODY}"));

        let MemoryOutput::Notes {
            notes: read,
            notices,
            directory,
        } = notes.found(json!({ "command": "read", "path": NOTE }))
        else {
            panic!("{FOUND_MSG}");
        };

        assert!(notices.is_empty());
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].body, NOTE_BODY);
        assert!(read[0].tags.is_empty());
        assert_eq!(
            read[0].origin.path(),
            notes.dir.join(NOTE).to_string_lossy()
        );
        assert_eq!(directory, Some(notes.dir.display().to_string()));
    }

    #[test_case(json!({ "command": "read", "path": "gone.md" }) ; "reading")]
    #[test_case(json!({ "command": "delete", "path": "gone.md" }) ; "deleting")]
    fn a_missing_note_is_not_found(input: Value) {
        let notes = fixture();
        notes.write(NOTE, BODY);

        let error = notes.text(input).unwrap_err();

        assert_eq!(error.failure, ToolFailure::NotFound);
        assert_eq!(error.message, missing("gone.md").message);
    }

    #[test]
    fn a_traversing_path_is_refused_before_anything_is_written() {
        let notes = fixture();

        let error = notes.text(write_input("../escape.md", BODY)).unwrap_err();

        assert_eq!(error.failure, ToolFailure::InvalidInput);
        assert_eq!(error.message, NAME_TRAVERSAL);
        assert!(!notes.dir.with_file_name("escape.md").exists());
    }

    #[test]
    fn an_oversized_write_never_reaches_disk() {
        let notes = fixture();

        let error = notes
            .text(write_input(NOTE, &"x".repeat(notes::MAX_FILE_BYTES + 1)))
            .unwrap_err();

        assert_eq!(error.failure, ToolFailure::InvalidInput);
        assert!(!notes.dir.join(NOTE).exists());
    }

    #[test_case(json!({ "command": "read" }), format!("{PATH_REQUIRED_FOR} read") ; "read_needs_a_path")]
    #[test_case(json!({ "command": "write", "content": "x" }), format!("{PATH_REQUIRED_FOR} write") ; "write_needs_a_path")]
    #[test_case(json!({ "command": "write", "path": NOTE }), WRITE_NEEDS_CONTENT.to_owned() ; "write_needs_content")]
    #[test_case(json!({ "command": "delete" }), format!("{PATH_REQUIRED_FOR} delete") ; "delete_needs_a_path")]
    #[test_case(json!({ "command": "zoom", "id": 0 }), ZOOM_NEEDS_LINE.to_owned() ; "zoom_needs_n")]
    #[test_case(json!({ "command": "zoom", "id": -1, "n": 1 }), ZOOM_NEEDS_LINE.to_owned() ; "zoom_needs_a_whole_id")]
    #[test_case(json!({ "command": "search" }), SEARCH_NEEDS_QUERY.to_owned() ; "search_needs_a_query")]
    #[test_case(json!({ "command": "search", "query": "-- !" }), SEARCH_NEEDS_WORDS.to_owned() ; "search_needs_words")]
    fn an_incoherent_call_is_rejected(input: Value, expected: String) {
        let Err(error) = call(input).request() else {
            panic!("{INCOHERENT_MSG}");
        };
        assert_eq!(error.failure, ToolFailure::InvalidInput);
        assert_eq!(error.message, expected);
    }

    #[test_case("list" ; "the_retired_list")]
    #[test_case("tags" ; "the_retired_tags")]
    fn an_unknown_command_is_refused_with_the_valid_ones(command: &str) {
        let Err(error) = MemoryTool.parse(&json!({ "command": command })) else {
            panic!("an unknown command must not parse");
        };
        let error = error.to_string();
        assert!(error.contains(command), "{error}");
        for valid in COMMANDS {
            assert!(error.contains(valid), "{error}");
        }
    }

    #[test_case(json!({ "command": "view" }), "view" ; "view")]
    #[test_case(json!({ "command": "zoom", "id": 368, "n": 8 }), "zoom 368+8" ; "zoom")]
    #[test_case(json!({ "command": "search", "query": "flaky tests" }), "search flaky tests" ; "search")]
    #[test_case(json!({ "command": "read", "path": NOTE }), "read a.md" ; "read")]
    fn the_header_describes_the_call(input: Value, expected: &str) {
        let HeaderResult::Plain(header) =
            smol::block_on(call(input).start_header(Path::new(TEST_ROOT)))
        else {
            panic!("memory headers are plain");
        };
        assert_eq!(header, expected);
    }

    #[test]
    fn a_view_lists_one_addressed_line_per_entry_under_its_heading() {
        let notes = fixture();
        notes.write(NOTE, BODY);
        notes.write(OTHER, EDITED);

        assert_eq!(
            notes.text(json!({ "command": "view" })).unwrap(),
            format!(
                "{}\n0+1|note {NOTE} {}\n1+1|note {OTHER} {}",
                view_heading(2, 2),
                BODY.replace('\n', " "),
                EDITED.replace('\n', " ")
            )
        );
    }

    #[test]
    fn an_empty_view_says_so() {
        let output = fixture().found(json!({ "command": "view" }));

        assert!(output.is_empty());
        assert_eq!(output.notices(), [notes::NO_MEMORIES.to_owned()]);
    }

    /// Entries kept word for word and too long to merge without a model leave
    /// the view over budget until they are summarized. What is left fills the
    /// budget, and the model still reads all of it.
    #[test]
    fn a_view_over_budget_says_how_many_of_the_oldest_entries_it_leaves_out() {
        let notes = fixture();
        let body = "x".repeat(NODE - 32);
        for index in 0..VIEW / NODE + 4 {
            notes.write(&format!("n{index}.md"), &body);
        }

        let output = notes.found(json!({ "command": "view" }));

        let [notice] = output.notices() else {
            panic!("one notice: {:?}", output.notices());
        };
        assert!(notice.ends_with(HIDDEN_ENTRIES), "{notice}");
        assert_eq!(capped_model_text(&output), output.as_display_text());
    }

    #[test_case(1, 1, "1 entry in 1 line, oldest first:" ; "one_of_each")]
    #[test_case(548, 72, "548 entries in 72 lines, oldest first:" ; "many")]
    fn a_view_heading_counts_entries_and_lines(entries: u64, lines: usize, expected: &str) {
        assert_eq!(view_heading(entries, lines), expected);
    }

    #[test]
    fn zoom_opens_a_line_into_the_two_it_was_made_from() {
        let notes = fixture();
        notes.write(NOTE, BODY);
        notes.write(OTHER, &"x".repeat(NODE));

        let MemoryOutput::Lines { heading, lines, .. } = notes.found(zoom_input(0, 2)) else {
            panic!("{FOUND_MSG}");
        };

        assert_eq!(heading, "0+2 was made from:");
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.id, line.count, line.pending))
                .collect::<Vec<_>>(),
            [(0, 1, false), (1, 1, true)]
        );
        assert_eq!(
            lines[0].text,
            format!("note {NOTE} {}", BODY.replace('\n', " "))
        );
        assert!(lines[1].text.starts_with(PENDING), "{}", lines[1].text);
    }

    /// Entries 0 to 3: `a.md` written then rewritten, `b.md` written then
    /// deleted.
    fn history() -> Fixture {
        let notes = fixture();
        notes.write(NOTE, BODY);
        notes.write(NOTE, EDITED);
        notes.write(OTHER, BODY);
        notes
            .text(json!({ "command": "delete", "path": OTHER }))
            .unwrap();
        notes
    }

    #[test_case(0, BODY, format!("note {NOTE}: {REWRITTEN_BY} 1") ; "a_rewritten_note")]
    #[test_case(1, EDITED, format!("note {NOTE}: {ENTRY_CURRENT}") ; "the_current_note")]
    #[test_case(2, BODY, format!("note {OTHER}: {DELETED_BY} 3") ; "a_deleted_note")]
    #[test_case(3, "", format!("delete {OTHER}: {ENTRY_CURRENT}") ; "the_deletion_itself")]
    fn zooming_into_one_entry_reads_it_whole_with_what_became_of_it(
        seq: u64,
        body: &str,
        status: String,
    ) {
        let MemoryOutput::Notes {
            notes: read,
            notices,
            ..
        } = history().found(zoom_input(seq, 1))
        else {
            panic!("{FOUND_MSG}");
        };

        assert_eq!(notices, [format!("Entry {seq}, {status}.")]);
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].body, body);
    }

    #[test]
    fn a_forgotten_entry_says_its_text_is_gone() {
        let notes = fixture();
        notes.write(NOTE, BODY);
        notes.store.forget(NOTE).unwrap();

        let MemoryOutput::Notes {
            notes: read,
            notices,
            ..
        } = notes.found(zoom_input(0, 1))
        else {
            panic!("{FOUND_MSG}");
        };

        assert_eq!(
            notices,
            [format!("Entry 0, forgotten {NOTE}: {ENTRY_FORGOTTEN}.")]
        );
        assert!(!read[0].body.contains(BODY), "{}", read[0].body);
    }

    #[test_case(0, 3, ZoomError::NotPowerOfTwo(3) ; "n_not_a_power_of_two")]
    #[test_case(1, 2, ZoomError::Misaligned { id: 1, n: 2 } ; "id_not_a_multiple_of_n")]
    #[test_case(0, 4, ZoomError::PastEnd { id: 0, n: 4, entries: 2 } ; "past_the_last_entry")]
    fn a_zoom_off_the_tree_is_refused(id: u64, n: u64, expected: ZoomError) {
        let notes = fixture();
        notes.write(NOTE, BODY);
        notes.write(OTHER, BODY);

        let error = notes.text(zoom_input(id, n)).unwrap_err();

        assert_eq!(error.failure, ToolFailure::InvalidInput);
        assert_eq!(error.message, expected.to_string());
    }

    /// A word in a note's name outweighs one in its text, and of two notes
    /// that match alike the newer comes first.
    #[test]
    fn search_ranks_name_matches_first_then_the_newest() {
        let notes = fixture();
        notes.write("flaky-tests.md", "# Flaky tests\nRetry the suite once.");
        notes.write("ci.md", "# CI\nThe flaky suite runs nightly.");
        notes.write("release.md", "# Release\nA flaky upload retries.");
        notes.write("unrelated.md", "# Other\nNothing to see.");

        let MemoryOutput::Hits { hits, notices, .. } =
            notes.found(json!({ "command": "search", "query": "Flaky" }))
        else {
            panic!("{FOUND_MSG}");
        };

        assert!(notices.is_empty());
        assert_eq!(
            hits.iter()
                .map(|hit| (hit.seq, hit.name.as_str()))
                .collect::<Vec<_>>(),
            [(0, "flaky-tests.md"), (2, "release.md"), (1, "ci.md")]
        );
        assert_eq!(hits[1].heading, "Release");
        assert_eq!(hits[1].line.as_deref(), Some("A flaky upload retries."));
        let release = notes.dir.join("release.md");
        assert_eq!(
            hits[1].path.as_deref(),
            Some(release.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn a_search_that_finds_nothing_says_so() {
        let notes = fixture();
        notes.write(NOTE, BODY);

        let output = notes.found(json!({ "command": "search", "query": "absent" }));

        assert!(output.is_empty());
        assert_eq!(output.as_display_text(), NO_HITS);
    }

    fn flaky_notes() -> Fixture {
        let notes = fixture();
        notes.write(FLAKY_TESTS, "# Flaky tests\nRetry the suite once.");
        notes.write(CI, "# CI\nThe flaky suite runs nightly.");
        notes.write(RELEASE, "# Release\nA flaky upload retries.");
        notes
    }

    fn judged_hits(
        notes: &Fixture,
        judge: &Judge,
    ) -> (Vec<String>, Vec<String>, Vec<DecisionNote>) {
        let input = json!({ "command": "search", "query": FLAKY_QUERY });
        let (Ok(Answer::Found(MemoryOutput::Hits { hits, notices, .. })), rows) =
            notes.noted(input, Some(judge))
        else {
            panic!("{FOUND_MSG}");
        };
        (
            hits.into_iter().map(|hit| hit.name).collect(),
            notices,
            rows,
        )
    }

    #[test]
    fn a_ranked_search_shows_the_relevant_matches_and_names_the_rest() {
        let notes = flaky_notes();
        let state = tempdir();
        let judge = note_judge(
            state.path(),
            |features| features.memory_search = FeatureMode::Enforce,
            NoteEngine::scoring(&[(CI, RELEVANT), (RELEASE, RELATED)]),
        );

        let (hits, notices, rows) = judged_hits(&notes, &judge);

        assert_eq!(hits, [CI, RELEASE]);
        assert_eq!(
            notices,
            [format!("1 {OMITTED_ONE}: {FLAKY_TESTS}. {OMITTED_HINT}")]
        );
        let [row] = rows.as_slice() else {
            panic!("one row for one ranked search, got {rows:?}");
        };
        assert_eq!(row.outcome, NoteOutcome::Acted);
        assert_eq!(row.summary, SEARCH_ROW);
        assert_eq!(row.anchor, NoteAnchor::Tool(CALL_ID.into()));
        smol::block_on(assert_effects(state.path(), &[DecisionEffect::Rerouted]));
    }

    #[test_case(FeatureMode::Off, false, None ; "off")]
    #[test_case(FeatureMode::Shadow, false, Some(NoteOutcome::Shadow) ; "shadow")]
    #[test_case(FeatureMode::Enforce, true, Some(NoteOutcome::FellBack) ; "engine_failed")]
    fn a_search_without_an_answer_keeps_the_keyword_order(
        mode: FeatureMode,
        fail: bool,
        outcome: Option<NoteOutcome>,
    ) {
        let notes = flaky_notes();
        let state = tempdir();
        let judge = note_judge(
            state.path(),
            |features| features.memory_search = mode,
            NoteEngine {
                fail,
                ..NoteEngine::scoring(&[(CI, RELEVANT)])
            },
        );

        let (hits, notices, rows) = judged_hits(&notes, &judge);

        assert_eq!(hits, [FLAKY_TESTS, RELEASE, CI]);
        assert!(notices.is_empty());
        let outcomes: Vec<NoteOutcome> = rows.iter().map(|row| row.outcome).collect();
        assert_eq!(outcomes, Vec::from_iter(outcome));
    }

    #[test]
    fn an_omission_notice_counts_what_it_does_not_name() {
        let names: Vec<String> = (0..OMITTED_NAMED + 2)
            .map(|index| format!("{index}.md"))
            .collect();
        let listed = names[..OMITTED_NAMED].join(", ");

        assert_eq!(
            omitted_notice(&names),
            format!(
                "{} {OMITTED_MANY}: {listed} and 2 more. {OMITTED_HINT}",
                names.len()
            )
        );
    }

    #[test]
    fn a_new_note_names_the_notes_it_may_repeat() {
        let notes = fixture();
        notes.write(RELEASE, RELEASE_NOTE);
        notes.write(FONTS, FONTS_NOTE);
        let state = tempdir();
        let judge = note_judge(
            state.path(),
            |features| features.memory_duplicates = FeatureMode::Advise,
            NoteEngine::scoring(&[(RELEASE, RELEVANT)]),
        );

        let (Ok(Answer::Changed { receipt, .. }), rows) =
            notes.noted(write_input(TAGS, TAGS_NOTE), Some(&judge))
        else {
            panic!("{RECEIPT_MSG}");
        };

        assert_eq!(
            receipt,
            format!("wrote {TAGS} (entry 2)\n`{RELEASE}` {DUPLICATE_ADVICE}")
        );
        assert_eq!(fs::read_to_string(notes.dir.join(TAGS)).unwrap(), TAGS_NOTE);
        let [row] = rows.as_slice() else {
            panic!("one row for one duplicate check, got {rows:?}");
        };
        assert_eq!(row.outcome, NoteOutcome::Acted);
        assert_eq!(row.summary, DUPLICATE_ROW);
        assert_eq!(row.details, [DUPLICATE_LINE]);
        smol::block_on(assert_effects(state.path(), &[DecisionEffect::Advised]));
    }

    fn duplicate_rows(
        mode: FeatureMode,
        engine: NoteEngine,
        cancelled: bool,
        writes: &[(&str, &str)],
    ) -> Vec<(String, Vec<DecisionNote>)> {
        let notes = fixture();
        notes.write(RELEASE, RELEASE_NOTE);
        let state = tempdir();
        let mut judge = note_judge(
            state.path(),
            |features| features.memory_duplicates = mode,
            engine,
        );
        if cancelled {
            let (trigger, cancel) = CancelToken::new();
            trigger.cancel();
            judge.cancel = cancel;
        }
        writes
            .iter()
            .map(|(name, content)| {
                let (Ok(Answer::Changed { receipt, .. }), rows) =
                    notes.noted(write_input(name, content), Some(&judge))
                else {
                    panic!("{RECEIPT_MSG}");
                };
                (receipt, rows)
            })
            .collect()
    }

    #[test]
    fn a_shadow_duplicate_check_leaves_the_receipt_alone() {
        let written = duplicate_rows(
            FeatureMode::Shadow,
            NoteEngine::scoring(&[(RELEASE, RELEVANT)]),
            false,
            &[(TAGS, TAGS_NOTE)],
        );

        let [(receipt, rows)] = written.as_slice() else {
            panic!("{RECEIPT_MSG}");
        };
        assert_eq!(receipt, &format!("wrote {TAGS} (entry 1)"));
        let summaries: Vec<&str> = rows.iter().map(|row| row.summary.as_str()).collect();
        assert_eq!(summaries, [SHADOW_DUPLICATE_ROW]);
    }

    #[test]
    fn a_failing_duplicate_check_falls_back_once_until_it_answers() {
        let written = duplicate_rows(
            FeatureMode::Advise,
            NoteEngine {
                fail: true,
                ..NoteEngine::scoring(&[(RELEASE, RELEVANT)])
            },
            false,
            &[(TAGS, TAGS_NOTE), (FONTS, FONTS_NOTE)],
        );

        let summaries: Vec<Vec<String>> = written
            .into_iter()
            .map(|(_, rows)| rows.into_iter().map(|row| row.summary).collect())
            .collect();
        assert_eq!(
            summaries,
            [
                vec![format!("{ENGINE_UNREACHABLE}; named no existing notes")],
                Vec::new()
            ]
        );
    }

    #[test_case(NoteEngine::scoring(&[(RELEASE, RELATED)]), false ; "nothing_confident")]
    #[test_case(NoteEngine::scoring(&[(RELEASE, RELEVANT)]), true ; "cancelled")]
    fn a_duplicate_check_that_names_nothing_has_no_row(engine: NoteEngine, cancelled: bool) {
        let written = duplicate_rows(FeatureMode::Advise, engine, cancelled, &[(TAGS, TAGS_NOTE)]);

        assert_eq!(written, [(format!("wrote {TAGS} (entry 1)"), Vec::new())]);
    }

    #[test]
    fn a_duplicate_row_never_carries_the_new_note_or_a_secret() {
        let leaked = format!("{TAGS_NOTE}\nTOKEN={SECRET}");
        let written = duplicate_rows(
            FeatureMode::Advise,
            NoteEngine::scoring(&[(RELEASE, RELEVANT)]),
            false,
            &[(TAGS, &leaked)],
        );

        let [(_, rows)] = written.as_slice() else {
            panic!("{RECEIPT_MSG}");
        };
        let [row] = rows.as_slice() else {
            panic!("one row for one duplicate check, got {rows:?}");
        };
        let text = format!("{}\n{}", row.summary, row.details.join("\n"));
        assert!(!text.contains(SECRET));
        assert!(!text.contains(TAGS));
    }

    #[test]
    fn a_rewrite_is_not_checked_for_duplicates() {
        let notes = fixture();
        notes.write(RELEASE, RELEASE_NOTE);
        notes.write(TAGS, TAGS_NOTE);
        let state = tempdir();
        let engine = NoteEngine::scoring(&[(RELEASE, RELEVANT)]);
        let calls = Arc::clone(&engine.calls);
        let judge = note_judge(
            state.path(),
            |features| features.memory_duplicates = FeatureMode::Advise,
            engine,
        );

        let Ok(Answer::Changed { receipt, .. }) =
            notes.judged(write_input(TAGS, TAGS_REWRITE), Some(&judge))
        else {
            panic!("{RECEIPT_MSG}");
        };

        assert_eq!(receipt, format!("wrote {TAGS} (entry 2)"));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    /// A reading call has one answer, so both sides read it: the reader gets
    /// the structure the card draws, and the model the one rendering of it.
    #[test_case(json!({ "command": "view" }) ; "a_view")]
    #[test_case(zoom_input(0, 1) ; "a_zoom")]
    #[test_case(json!({ "command": "search", "query": "picker" }) ; "a_search")]
    #[test_case(json!({ "command": "read", "path": NOTE }) ; "a_read")]
    fn a_reading_call_shows_the_model_what_the_reader_sees(input: Value) {
        let notes = fixture();
        notes.write(NOTE, NOTE_BODY);

        let out = notes.execute(input);

        let Ok(ToolOutput::Memory(output)) = &out.output else {
            panic!("{FOUND_MSG}");
        };
        assert_eq!(
            out.model_output.as_deref(),
            Some(output.as_display_text().as_str())
        );
        assert!(output.as_display_text().contains("picker"));
    }

    #[test]
    fn a_read_reports_the_directory_so_notes_can_be_edited() {
        let notes = fixture();
        notes.write(NOTE, BODY);

        let out = notes
            .text(json!({ "command": "read", "path": NOTE }))
            .unwrap();

        assert!(
            out.starts_with(&format!("{MEMORY_DIRECTORY_LABEL}{}", notes.dir.display())),
            "{out}"
        );
    }

    /// A write's reply is a receipt, so rendering it is rendering nothing. The
    /// note is what the reader came for, and the model wrote it and does not
    /// need it back.
    #[test]
    fn a_write_draws_the_note_and_replies_with_its_receipt() {
        let out = fixture().execute(write_input(NOTE, NOTE_BODY));

        assert_eq!(out.model_output, Some(format!("wrote {NOTE} (entry 0)")));
        assert_eq!(markdown(out), NOTE_BODY, "{BODY_MSG}");
    }

    /// Nothing to render is not a reason to render nothing: an empty note
    /// would leave the row with no body at all, so the receipt stands in.
    #[test]
    fn a_blank_note_falls_back_to_its_receipt() {
        let out = fixture().execute(write_input(NOTE, "  \n "));

        assert_eq!(out.model_output, None, "{BODY_MSG}");
        assert_eq!(markdown(out), format!("wrote {NOTE} (entry 0)"));
    }

    /// The notes live outside the project, so the host only learns a tab on
    /// one is stale from the call that changed it.
    #[test_case(write_input(NOTE, EDITED), true ; "a_write")]
    #[test_case(json!({ "command": "delete", "path": NOTE }), true ; "a_delete")]
    #[test_case(json!({ "command": "read", "path": NOTE }), false ; "a_read")]
    fn a_local_change_names_the_note_it_changed(input: Value, changes: bool) {
        let notes = fixture();
        notes.write(NOTE, BODY);

        let out = notes.execute(input);

        let expected = changes.then(|| notes.dir.join(NOTE).to_string_lossy().into_owned());
        assert_eq!(out.written_path, expected, "{CHANGED_NOTE_MSG}");
    }

    /// The call is refused before any store is opened, so a bad call never
    /// touches the notes.
    #[test]
    fn a_failing_call_is_reported_as_a_tool_error() {
        let parsed = MemoryTool
            .parse(&json!({ "command": "read" }))
            .expect("valid input");

        let out = smol::block_on(parsed.execute(&stub_ctx(&AgentMode::Build)));

        assert!(out.is_error);
        assert_eq!(out.failure, Some(ToolFailure::InvalidInput));
        assert!(out.output.unwrap_err().starts_with("error: "));
    }

    /// Write and delete declare their target so the permission layer can see
    /// the file before it changes.
    #[test_case(write_input(NOTE, BODY), true ; "a_write")]
    #[test_case(json!({ "command": "delete", "path": NOTE }), true ; "a_delete")]
    #[test_case(json!({ "command": "read", "path": NOTE }), false ; "a_read")]
    #[test_case(json!({ "command": "view" }), false ; "a_view")]
    fn a_mutating_call_declares_the_file_it_touches(input: Value, mutates: bool) {
        let cwd = tempdir();
        let dir = local_dir(cwd.path()).unwrap();
        let ctx = stub_ctx(&AgentMode::Build);

        let targets = checked(input, cwd.path(), &ctx).mutation_targets(&ctx);

        let expected: Vec<PathBuf> = mutates.then(|| dir.join(NOTE)).into_iter().collect();
        assert_eq!(targets, expected);
    }

    #[test]
    fn a_note_is_never_recorded_even_inside_the_session_directory() {
        let cwd = tempdir();
        let write = call_at(write_input(NOTE, BODY), cwd.path());
        assert_eq!(
            write.record_scope(&stub_ctx(&AgentMode::Build), cwd.path()),
            None
        );
    }

    /// The registration is mutating so a change is gated; reading has to
    /// report itself as the read it is or plan mode refuses it.
    #[test_case("view", ToolEffect::ReadOnly ; "view_is_a_read")]
    #[test_case("zoom", ToolEffect::ReadOnly ; "zoom_is_a_read")]
    #[test_case("search", ToolEffect::ReadOnly ; "search_is_a_read")]
    #[test_case("read", ToolEffect::ReadOnly ; "read_is_a_read")]
    #[test_case("write", REGISTERED_EFFECT ; "write_keeps_the_registered_effect")]
    #[test_case("delete", REGISTERED_EFFECT ; "delete_keeps_the_registered_effect")]
    fn the_call_effect_follows_the_command(command: &str, expected: ToolEffect) {
        let parsed = call(json!({ "command": command, "path": NOTE, "content": "x" }));
        assert_eq!(parsed.call_effect(REGISTERED_EFFECT), expected);
    }

    #[test_case(json!({ "command": "view" }) ; "a_view")]
    #[test_case(json!({ "command": "search", "query": "x", "path": NOTE }) ; "a_search")]
    #[test_case(zoom_input(0, 1) ; "a_zoom")]
    fn a_call_naming_no_note_asks_for_the_whole_directory(input: Value) {
        let cwd = tempdir();
        let dir = local_dir(cwd.path()).unwrap();
        let ctx = stub_ctx(&AgentMode::Build);
        let call = checked(input, cwd.path(), &ctx);

        let scopes = smol::block_on(call.permission_scopes(&ctx)).unwrap();

        assert_eq!(
            scopes.scopes,
            vec![dir.join("**").to_string_lossy().into_owned()]
        );
    }

    #[test]
    fn a_call_naming_a_note_asks_only_for_that_file() {
        let cwd = tempdir();
        let dir = local_dir(cwd.path()).unwrap();
        let ctx = stub_ctx(&AgentMode::Build);
        let input = json!({ "command": "read", "path": NOTE });
        let read = checked(input, cwd.path(), &ctx);

        let scopes = smol::block_on(read.permission_scopes(&ctx)).unwrap();

        assert_eq!(
            scopes.scopes,
            vec![dir.join(NOTE).to_string_lossy().into_owned()]
        );
    }

    fn shared_dir(name: &str) -> PathBuf {
        collection_dir(
            &StateDir::resolve().unwrap(),
            &Collection::new(name).unwrap(),
        )
    }

    /// Gives `name` a row in the run's state, which every test shares.
    fn collection(name: &str, draft: CollectionDraft) {
        let journal = MemoryJournal::open(&StateDir::resolve().unwrap()).unwrap();
        let created = journal.collections().create(
            &Collection::new(name).unwrap(),
            &draft,
            CreatedBy::Operator,
            GENERAL,
        );
        match created {
            Ok(_) | Err(CollectionStoreError::NameTaken(_)) => {}
            Err(error) => panic!("{error}"),
        }
    }

    fn everywhere(sensitive: bool) -> CollectionDraft {
        CollectionDraft {
            everywhere: true,
            sensitive,
            ..CollectionDraft::default()
        }
    }

    #[test]
    fn permission_rules_cover_every_visible_collection_and_no_other() {
        let cwd = tempdir();
        collection(HIDDEN_COLLECTION, CollectionDraft::default());
        collection(SENSITIVE_COLLECTION, everywhere(true));

        let visible = visible(cwd.path(), &SpaceContext::detached()).unwrap();
        let scopes: Vec<String> = permission_rules(&visible)
            .into_iter()
            .filter_map(|rule| rule.scope)
            .collect();

        for dir in [
            local_dir(cwd.path()).unwrap(),
            shared_dir(DEFAULT_COLLECTION),
        ] {
            let scope = format!("{}/**", dir.display());
            assert!(scopes.contains(&scope), "{scope}");
        }
        for hidden in [HIDDEN_COLLECTION, SENSITIVE_COLLECTION] {
            assert!(
                scopes.iter().all(|scope| !scope.contains(hidden)),
                "{INVISIBLE_MSG}"
            );
        }
    }

    #[test_case(json!({ "command": "write", "path": NOTE, "content": BODY }) ; "no_collection")]
    #[test_case(json!({ "command": "write", "path": NOTE, "content": BODY, "collection": LOCAL }) ; "local")]
    fn a_write_goes_to_local_unless_it_names_another_collection(input: Value) {
        let cwd = tempdir();
        let ctx = stub_ctx(&AgentMode::Build);

        let targets = checked(input, cwd.path(), &ctx).mutation_targets(&ctx);

        assert_eq!(targets, [local_dir(cwd.path()).unwrap().join(NOTE)]);
    }

    #[test]
    fn a_write_naming_a_shared_collection_goes_there() {
        let cwd = tempdir();
        collection(WORK_COLLECTION, everywhere(false));
        let input = json!({ "command": "write", "path": NOTE, "content": BODY, "collection": WORK_COLLECTION });
        let ctx = stub_ctx(&AgentMode::Build);

        let targets = checked(input, cwd.path(), &ctx).mutation_targets(&ctx);

        assert_eq!(targets, [shared_dir(WORK_COLLECTION).join(NOTE)]);
    }

    #[test_case(DEFAULT_COLLECTION, None, true ; "the_fallback")]
    #[test_case(HIDDEN_COLLECTION, Some(CollectionDraft::default()), false ; "one_without_a_target_here")]
    #[test_case(SENSITIVE_COLLECTION, Some(everywhere(true)), false ; "a_sensitive_one_without_a_confirmed_project")]
    fn a_call_reaches_only_visible_collections(
        name: &str,
        draft: Option<CollectionDraft>,
        reached: bool,
    ) {
        let cwd = tempdir();
        if let Some(draft) = draft {
            collection(name, draft);
        }
        let input = json!({ "command": "delete", "path": NOTE, "collection": name });

        let place = call_at(input, cwd.path())
            .reach(&stub_ctx(&AgentMode::Build))
            .map(|reach| reach.place);

        match reached {
            true => assert_eq!(
                place.unwrap(),
                Place::Shared(Collection::new(name).unwrap())
            ),
            false => {
                let refused = place.unwrap_err().to_string();
                assert!(refused.contains(NOT_VISIBLE), "{refused}");
                assert!(refused.contains(LOCAL), "{refused}");
            }
        }
    }

    #[test]
    fn a_view_opens_with_the_catalog() {
        let cwd = tempdir();
        let ctx = stub_ctx(&AgentMode::Build);
        let view = Box::new(call_at(json!({ "command": "view" }), cwd.path()));

        let result = smol::block_on(view.execute(&ctx));

        let Ok(ToolOutput::Memory(output)) = result.output else {
            panic!("{FOUND_MSG}");
        };
        let catalog = &output.notices()[0];
        assert!(catalog.starts_with(CATALOG_HEADING), "{catalog}");
        assert!(catalog.contains(&format!("- {LOCAL} (")), "{catalog}");
        assert!(
            catalog.contains(&format!("- {DEFAULT_COLLECTION} (")),
            "{catalog}"
        );
    }

    /// What `ctx` answers a call from the folder of `spaces` with.
    fn run_in(spaces: &Spaces, ctx: &ToolContext, input: Value) -> ToolExecResult {
        let call = Box::new(call_at(input, &spaces.cwd));
        smol::block_on(call.execute(ctx))
    }

    fn ctx_of(spaces: &Spaces, space: SpaceId) -> ToolContext {
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.space = spaces.context(space);
        ctx
    }

    #[test]
    fn hidden_and_missing_collections_answer_alike_and_ask_nobody() {
        let spaces = Spaces::new(DecidedBy::Operator);
        everywhere_in(&spaces.state, HIDDEN_COLLECTION, spaces.home);
        let mut ctx = stub_ctx_in(&spaces.cwd, Vec::new());
        ctx.space = spaces.context(spaces.other);
        crate::tools::native::register(&ctx.registry).unwrap();

        let [hidden, missing] = [HIDDEN_COLLECTION, WORK_COLLECTION].map(|name| {
            let refused = smol::block_on(tool_dispatch::run(
                &ctx.registry,
                None,
                CALL_ID.to_owned(),
                MEMORY_TOOL_NAME,
                &json!({ "command": "view", "collection": name }),
                &ctx,
                Emit::Silent,
            ));
            refused.output.as_text().replace(name, "")
        });

        assert!(hidden.contains(NOT_VISIBLE), "{hidden}");
        assert_eq!(hidden, missing);
    }

    #[test]
    fn a_call_is_checked_once_and_judged_again_when_it_runs() {
        let spaces = Spaces::new(DecidedBy::Operator);
        everywhere_in(&spaces.state, WORK_COLLECTION, spaces.home);
        spaces.share(ItemKind::Memory, WORK_COLLECTION, Some(Access::Use));
        let ctx = ctx_of(&spaces, spaces.other);
        let input = json!({ "command": "view", "collection": WORK_COLLECTION });
        let call = Box::new(checked(input, &spaces.cwd, &ctx));

        spaces.share(ItemKind::Memory, WORK_COLLECTION, None);

        assert!(smol::block_on(call.permission_scopes(&ctx)).is_some());
        let refused = smol::block_on(call.execute(&ctx)).output.unwrap_err();
        assert!(refused.contains(NOT_VISIBLE), "{refused}");
    }

    #[test_case(write_input(NOTE, EDITED) ; "write")]
    #[test_case(json!({ "command": "delete", "path": NOTE }) ; "delete")]
    fn read_share_refuses_changes(mut input: Value) {
        let spaces = Spaces::new(DecidedBy::Operator);
        let store = everywhere_in(&spaces.state, WORK_COLLECTION, spaces.home);
        store.write(NOTE, BODY, &EntryOrigin::External).unwrap();
        spaces.share(ItemKind::Memory, WORK_COLLECTION, Some(Access::Read));
        input["collection"] = json!(WORK_COLLECTION);

        let refused = run_in(&spaces, &ctx_of(&spaces, spaces.other), input);

        assert_eq!(refused.output.unwrap_err(), format!("error: {READ_SHARE}"));
        assert_eq!(
            fs::read_to_string(store.source().dir().join(NOTE)).unwrap(),
            BODY
        );
    }

    #[test]
    fn unsharing_reaches_the_next_call() {
        let spaces = Spaces::new(DecidedBy::Operator);
        everywhere_in(&spaces.state, WORK_COLLECTION, spaces.home);
        let ctx = ctx_of(&spaces, spaces.other);
        let refused = || {
            let input = json!({ "command": "view", "collection": WORK_COLLECTION });
            run_in(&spaces, &ctx, input).is_error
        };

        spaces.share(ItemKind::Memory, WORK_COLLECTION, Some(Access::Use));
        assert!(!refused());
        spaces.share(ItemKind::Memory, WORK_COLLECTION, None);
        assert!(refused());
    }

    #[test_case(json!({ "command": "view", "collection": DEFAULT_COLLECTION }) ; "view")]
    #[test_case(json!({ "command": "read", "path": NOTE, "collection": DEFAULT_COLLECTION }) ; "read")]
    #[test_case(json!({ "command": "search", "query": BODY, "collection": DEFAULT_COLLECTION }) ; "search")]
    #[test_case(json!({ "command": "write", "path": NOTE, "content": BODY, "collection": DEFAULT_COLLECTION }) ; "write")]
    fn a_run_without_global_memory_reaches_no_collection(input: Value) {
        let cwd = tempdir();
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.config.no_global_memory = true;

        let refused = smol::block_on(call_at(input, cwd.path()).preflight(&ctx)).unwrap_err();

        assert_eq!(refused.to_string(), GLOBAL_WITHHELD);
    }

    #[test]
    fn a_run_without_global_memory_keeps_its_project_notes() {
        let cwd = tempdir();
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.config.no_global_memory = true;

        let targets = checked(write_input(NOTE, BODY), cwd.path(), &ctx).mutation_targets(&ctx);

        assert_eq!(targets, [local_dir(cwd.path()).unwrap().join(NOTE)]);
    }

    #[test]
    fn the_inventory_lists_collection_notes_after_the_projects() {
        let notes = fixture();
        notes.put(NOTE, BODY);
        notes
            .shared_store(DEFAULT_COLLECTION)
            .write(OTHER, BODY, &EntryOrigin::External)
            .unwrap();

        let found = inventory_with(
            &notes.shared_reach(Place::Local).visible,
            &Mutex::new(notes::TokenCache::default()),
        );

        let names: Vec<&str> = found.notes.iter().map(|note| note.name.as_str()).collect();
        assert_eq!(
            names,
            [
                NOTE.to_owned(),
                format!("global/{DEFAULT_COLLECTION}/{OTHER}")
            ]
        );
    }

    /// Every note-touching tool needs a rule for every directory notes can
    /// live in, or the model gets a prompt for its own scratchpad.
    #[test]
    fn local_rules_cover_each_tool_that_touches_notes() {
        let temp = tempdir();
        let rules = local_rules(temp.path());
        assert!(!rules.is_empty(), "the state directory always resolves");
        for tool in iter::once(&MEMORY_TOOL_NAME).chain(FILE_TOOLS) {
            assert!(
                rules.iter().any(|rule| {
                    matches!(&rule.tool, ToolKey::Native(name) if &**name == *tool)
                }),
                "no rule for {tool}"
            );
        }
        assert!(
            rules.iter().all(|rule| rule.effect == Effect::Allow),
            "memory rules only ever grant"
        );
        assert!(
            rules
                .iter()
                .all(|rule| rule.scope.as_ref().is_some_and(|s| s.ends_with("/**"))),
            "rules are directory-scoped"
        );
    }

    #[test]
    fn memory_inventory_lists_each_file_once_with_on_load_body_tokens() {
        const INVENTORY_BODY: &str = "remember this exact convention";
        let notes = fixture();
        notes.put(
            "project.md",
            &format!("---\ntags: [project, rust]\n---\n{INVENTORY_BODY}"),
        );

        let found = inventory_with(
            &notes.reach().visible,
            &Mutex::new(notes::TokenCache::default()),
        );

        assert_eq!(found.directory, Some(notes.dir));
        assert_eq!(found.unreadable_files, 0);
        assert_eq!(
            found.notes,
            [MemoryNoteInventory {
                name: "project.md".to_owned(),
                on_load_tokens: estimate_tokens(INVENTORY_BODY),
            }]
        );
    }

    fn shared_flaky_notes() -> Fixture {
        let notes = flaky_notes();
        notes
            .shared_store(DEFAULT_COLLECTION)
            .write(SHARED_FLAKY, SHARED_FLAKY_NOTE, &EntryOrigin::External)
            .unwrap();
        notes
    }

    fn search_hits(notes: &Fixture, input: Value) -> MemoryOutput {
        let reach = notes.shared_reach(Place::Local);
        match notes.reached(&reach, input, None) {
            Ok(Answer::Found(output)) => output,
            _ => panic!("{FOUND_MSG}"),
        }
    }

    #[test]
    fn a_search_reaches_every_visible_collection_and_names_it() {
        let notes = shared_flaky_notes();

        let output = search_hits(&notes, json!({ "command": "search", "query": FLAKY_QUERY }));

        let MemoryOutput::Hits { hits, notices, .. } = &output else {
            panic!("{FOUND_MSG}");
        };
        let named: Vec<(&str, Option<&str>)> = hits
            .iter()
            .map(|hit| (hit.name.as_str(), hit.collection.as_deref()))
            .collect();
        assert!(
            named.contains(&(SHARED_FLAKY, Some(DEFAULT_COLLECTION))),
            "{named:?}"
        );
        assert!(named.contains(&(FLAKY_TESTS, None)), "{named:?}");
        assert!(notices.contains(&COLLECTION_READ_HINT.to_owned()));
        assert!(output.as_display_text().contains(&format!(
            "{SHARED_FLAKY} in collection \"{DEFAULT_COLLECTION}\""
        )),);
    }

    #[test]
    fn a_search_naming_a_collection_stays_in_it() {
        let notes = shared_flaky_notes();

        let output = search_hits(
            &notes,
            json!({ "command": "search", "query": FLAKY_QUERY, "collection": LOCAL }),
        );

        let MemoryOutput::Hits { hits, .. } = &output else {
            panic!("{FOUND_MSG}");
        };
        assert!(!hits.is_empty());
        assert!(hits.iter().all(|hit| hit.collection.is_none()));
    }

    #[test]
    fn a_new_note_names_a_near_duplicate_in_another_collection() {
        let notes = fixture();
        notes
            .shared_store(DEFAULT_COLLECTION)
            .write(RELEASE, RELEASE_NOTE, &EntryOrigin::External)
            .unwrap();
        let state = tempdir();
        let judge = note_judge(
            state.path(),
            |features| features.memory_duplicates = FeatureMode::Advise,
            NoteEngine::scoring(&[(RELEASE, RELEVANT)]),
        );
        let reach = notes.shared_reach(Place::Local);

        let Ok(Answer::Changed { receipt, .. }) =
            notes.reached(&reach, write_input(TAGS, TAGS_NOTE), Some(&judge))
        else {
            panic!("{RECEIPT_MSG}");
        };

        assert_eq!(
            receipt,
            format!(
                "wrote {TAGS} (entry 0)\n`{RELEASE}`{IN_COLLECTION} `{DEFAULT_COLLECTION}` {DUPLICATE_ADVICE}"
            )
        );
    }

    /// Writes [`TAGS`] into a `work` collection that excludes [`WORK_EXCLUDES`],
    /// with an engine that places it in `local` at `confidence`: whether the
    /// note was written, and what the call answered.
    fn placed_write(mode: FeatureMode, confidence: f64) -> (bool, String) {
        let notes = fixture();
        let work = Collection::new(WORK_COLLECTION).unwrap();
        let draft = CollectionDraft {
            everywhere: true,
            excludes: WORK_EXCLUDES.to_owned(),
            ..CollectionDraft::default()
        };
        MemoryJournal::open(&notes.state_dir())
            .unwrap()
            .collections()
            .create(&work, &draft, CreatedBy::Operator, GENERAL)
            .unwrap();
        let reach = notes.shared_reach(Place::Shared(work));
        let state = tempdir();
        let judge = note_judge(
            state.path(),
            |features| features.memory_placement = mode,
            PlacementEngine::picking(&Placement::Local, confidence),
        );

        let answer = notes.reached(&reach, write_input(TAGS, TAGS_NOTE), Some(&judge));

        let written = reach
            .store
            .journal()
            .live(reach.store.scope(), TAGS)
            .unwrap()
            .is_some();
        let said = match answer {
            Ok(Answer::Changed { receipt, .. }) => receipt,
            Ok(Answer::Found(_)) => panic!("{RECEIPT_MSG}"),
            Err(error) => error.to_string(),
        };
        (written, said)
    }

    #[test_case(FeatureMode::Advise, SURE, true, true ; "advise_writes_and_names_the_pick")]
    #[test_case(FeatureMode::Enforce, SURE, false, true ; "enforce_refuses_and_names_the_pick")]
    #[test_case(FeatureMode::Enforce, UNSURE, true, false ; "enforce_unsure_writes_quietly")]
    #[test_case(FeatureMode::Shadow, SURE, true, false ; "shadow_writes_quietly")]
    fn a_write_hears_where_its_note_belongs(
        mode: FeatureMode,
        confidence: f64,
        written: bool,
        named: bool,
    ) {
        let (was_written, said) = placed_write(mode, confidence);

        assert_eq!(was_written, written, "{said}");
        let pick = format!("collection `{LOCAL}` ({confidence:.2})");
        assert_eq!(said.contains(&pick), named, "{said}");
        assert_eq!(said.contains(PLACEMENT_REFUSED), !written, "{said}");
    }

    #[test]
    fn permission_contract_is_the_registered_native_identity() {
        let registry = ToolRegistry::new();
        crate::tools::native::register(&registry).unwrap();
        let registered = registry.get(MEMORY_TOOL_NAME).unwrap();
        assert_eq!(
            registered.source.permission_identity(MEMORY_TOOL_NAME),
            Some((
                PermissionSubject::Native {
                    owner: OWNER.into(),
                    contract: permission_contract().into(),
                },
                PermissionExecutorKind::Native,
            ))
        );
    }
}
