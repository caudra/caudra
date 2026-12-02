//! `graph`: `.cgraph` graph files a `code` snippet creates, reads and patches through the `graph`
//! module. Reads go to the file's engine ([`crate::code::graph`]), and a patch is checked and
//! written atomically there.
//!
//! A graph lives in the project, or under `private:` in the project's own folder in Caudra's
//! state directory. `create` and `patch` ask as a file write does, for the file they write, and
//! every other call asks to read each file it reads, so a file tool's rules hold graphs too.

use std::borrow::Cow;
use std::fs::{self, OpenOptions};
use std::future;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

use caudra_graph::{Diff, Document, Instant, SIZE_CAP_BYTES, validate};
use caudra_storage::StateDir;
use caudra_storage::media::MediaHash;
use caudra_storage::paths::incremental_canonicalize;
use caudra_storage::projects::project_graphs_dir;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tracing::warn;

use crate::code::graph::protocol::{
    Answer, Claims, DEFAULT_DEPTH, DEFAULT_MAX_HOPS, Direction, Find, Neighbors, Patch, PatchOp,
    Paths, Read, View, Window,
};
use crate::code::graph::{self as graphs, GraphError, Graphs, Stop};
use crate::media::store_for;
use crate::media_diff::fenced;
use crate::permissions::{
    PermissionAuthorityProfile, PermissionResourceAccess, PermissionResourceKind, PermissionRisk,
    filesystem_permission_resource,
};
use crate::tools::native::media_diff_call::{at_revision, history};
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure,
    ToolInvocation,
};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext, relative_path, resolve_path};
use crate::types::{TextOutput, ToolOutput};

pub const NAME: &str = "graph";
pub const DESCRIPTION: &str =
    "Creates, reads and patches .cgraph graph files for the `graph` module of the `code` tool.";
pub const UNAVAILABLE: &str = "graph is unavailable in this session. It works on this machine's files, so it needs the session's tools to run here and the `files` tool group turned on in the profile and `disabled_tools`";
/// What names a graph in the project's private folder rather than in the project.
pub const PRIVATE_PREFIX: &str = "private:";
const EXTENSION: &str = "cgraph";
const DEFAULT_PRESET: &str = "blank";
const DEFAULT_AGAINST: &str = "HEAD";
/// Who a patch is recorded by when the call belongs to no stored session.
const UNSAVED_WRITER: &str = "agent:caudra";
const SESSION_WRITER: &str = "session:";
const HEX_DIGITS: usize = 64;
/// The most diagnostics `open` lists as warnings, and `validate` lists.
const MAX_WARNINGS: usize = 20;
const MAX_DIAGNOSTICS: usize = 100;
/// The most lines and bytes of a diff's summary.
const MAX_DIFF_LINES: usize = 200;
const MAX_DIFF_BYTES: usize = 8 * 1024;
const ACTION_FIELD: &str = "action";
const GRAPH_FIELD: &str = "graph";
const PATH_FIELD: &str = "path";
const SHA256_FIELD: &str = "sha256";
const AGAINST_FIELD: &str = "against";
const OPS_FIELD: &str = "ops";
const MISSING_FIELD: &str = "missing";
const UNKNOWN_ACTION: &str = "action names no graph call. Use one of create, open, schema, get, find, neighbors, paths, evidence, claims, facts, query, patch, validate or diff";
const GRAPH_SHAPE: &str = "graph names no graph file. Pass what graph.open or graph.create returned, or the path of a .cgraph file";
const AGAINST_SHAPE: &str = "against names nothing to compare with. Pass a .cgraph path, a git revision, or a sha256 an earlier graph call returned";
const NOT_CGRAPH: &str = "is not a .cgraph file. Name a file that ends in .cgraph";
const PRIVATE_NAME: &str =
    "names no file in the private folder. Write private:<name>.cgraph, with no folders in the name";
const UNRESOLVED: &str = "cannot be resolved. Check the path";
const EXISTS: &str =
    "already exists. Open it with graph.open, or create the graph under another name";
const ABSENT: &str = "does not exist. Create it with graph.create, or check the path";
const NO_STATE: &str = "Caudra's state directory is unavailable, so the private folder cannot be reached. Use a path in the project";
const NO_BASE: &str = "graph.patch needs the sha256 of the version it changes. Pass the handle graph.open returned, or pass base";
const NOT_KEPT: &str = "is not a version an earlier graph call in this session returned. Diff against a git revision or another file";
const NOT_IN_REVISION: &str = "(not in the revision)";
const MORE_CHANGES: &str = "more changes are left out";

/// Every call the tool makes, by the name its `action` gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Create,
    Open,
    Schema,
    Get,
    Find,
    Neighbors,
    Paths,
    Evidence,
    Claims,
    Facts,
    Query,
    Patch,
    Validate,
    Diff,
}

impl Action {
    const ALL: [Self; 14] = [
        Self::Create,
        Self::Open,
        Self::Schema,
        Self::Get,
        Self::Find,
        Self::Neighbors,
        Self::Paths,
        Self::Evidence,
        Self::Claims,
        Self::Facts,
        Self::Query,
        Self::Patch,
        Self::Validate,
        Self::Diff,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Create => "create",
            Self::Open => "open",
            Self::Schema => "schema",
            Self::Get => "get",
            Self::Find => "find",
            Self::Neighbors => "neighbors",
            Self::Paths => "paths",
            Self::Evidence => "evidence",
            Self::Claims => "claims",
            Self::Facts => "facts",
            Self::Query => "query",
            Self::Patch => "patch",
            Self::Validate => "validate",
            Self::Diff => "diff",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.name() == name)
    }

    fn writes(self) -> bool {
        matches!(self, Self::Create | Self::Patch)
    }
}

/// Every field a call may carry besides `action`, `graph`, `path`, `ops` and `against`, as the
/// `graph` module names them.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Args {
    preset: Option<String>,
    title: Option<String>,
    ids: Vec<String>,
    #[serde(rename = "type")]
    type_name: Option<String>,
    text: Option<String>,
    #[serde(rename = "where")]
    conditions: Map<String, Value>,
    order_by: Option<String>,
    descending: bool,
    view: View,
    limit: Option<usize>,
    offset: Option<usize>,
    via: Vec<String>,
    direction: Direction,
    depth: Option<usize>,
    from: Option<String>,
    to: Option<String>,
    max_hops: Option<usize>,
    predicate: Option<String>,
    subjects: Vec<String>,
    include_retired: bool,
    id: Option<String>,
    gql: Option<String>,
    params: Map<String, Value>,
    base: Option<String>,
}

impl Args {
    fn window(&self) -> Window {
        let default = Window::default();
        Window {
            limit: self.limit.unwrap_or(default.limit),
            offset: self.offset.unwrap_or(default.offset),
        }
    }
}

/// What a `diff` call compares the graph with.
#[derive(Clone, Debug, PartialEq)]
enum Against {
    File(String),
    Revision(String),
    /// A version an earlier call of this session returned, by its SHA-256.
    Version(String),
}

impl Against {
    fn parse(value: Option<&Value>) -> Result<Self, ParseError> {
        let named = match value {
            None | Some(Value::Null) => DEFAULT_AGAINST,
            Some(Value::String(named)) => named,
            Some(Value::Object(handle)) => handle
                .get(SHA256_FIELD)
                .or_else(|| handle.get(PATH_FIELD))
                .and_then(Value::as_str)
                .ok_or_else(|| invalid(AGAINST_SHAPE))?,
            Some(_) => return Err(invalid(AGAINST_SHAPE)),
        };
        Ok(match named {
            sha if is_sha256(sha) => Self::Version(sha.to_owned()),
            file if file.starts_with(PRIVATE_PREFIX) || is_graph_file(Path::new(file)) => {
                Self::File(file.to_owned())
            }
            revision => Self::Revision(revision.to_owned()),
        })
    }

    fn shown(&self) -> &str {
        match self {
            Self::File(named) | Self::Revision(named) | Self::Version(named) => named,
        }
    }
}

/// Where a call reads or writes, settled once before it asks.
#[derive(Clone, Debug)]
struct Target {
    path: PathBuf,
    /// The path as results name it, which a later call takes back.
    shown: String,
    /// The other file a diff compares with.
    other: Option<PathBuf>,
    /// Where the repository holding the file reads its objects from, for a diff with a revision.
    objects: Vec<PathBuf>,
}

pub struct GraphTool;

impl Tool for GraphTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        let actions: Vec<&str> = Action::ALL.iter().map(|action| action.name()).collect();
        let strings = json!({"type": "array", "items": {"type": "string"}});
        json!({"type": "object", "properties": {
            ACTION_FIELD: {"type": "string", "enum": actions},
            PATH_FIELD: {"type": "string", "description": "For create: the new .cgraph file, or private:<name>.cgraph"},
            GRAPH_FIELD: {"description": "What create or open returned, or the file's path"},
            "preset": {"type": "string"},
            "title": {"type": "string"},
            "ids": strings,
            "type": {"type": "string"},
            "text": {"type": "string"},
            "where": {"type": "object"},
            "order_by": {"type": "string"},
            "descending": {"type": "boolean"},
            "view": {"type": "object"},
            "limit": {"type": "integer", "minimum": 0},
            "offset": {"type": "integer", "minimum": 0},
            "via": strings,
            "direction": {"type": "string", "enum": ["out", "in", "both"]},
            "depth": {"type": "integer", "minimum": 0},
            "from": {"type": "string"},
            "to": {"type": "string"},
            "max_hops": {"type": "integer", "minimum": 0},
            "predicate": {"type": "string"},
            "subjects": strings,
            "include_retired": {"type": "boolean"},
            "id": {"type": "string"},
            "gql": {"type": "string"},
            "params": {"type": "object"},
            OPS_FIELD: {"type": "array", "items": {"type": "object"}},
            "base": {"type": "string"},
            AGAINST_FIELD: {"description": "For diff: another .cgraph file, a git revision, or a sha256 an earlier call returned"},
        }, "required": [ACTION_FIELD], "additionalProperties": false})
    }

    fn audience(&self) -> ToolAudience {
        ToolAudience::MAIN | ToolAudience::GENERAL_SUB
    }

    fn tool_kind(&self) -> Option<&str> {
        Some("write")
    }

    fn has_read_only_calls(&self) -> bool {
        true
    }

    fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
        GraphCall::parse(input).map(|call| Box::new(call) as Box<dyn ToolInvocation>)
    }
}

pub fn available(ctx: &ToolContext) -> bool {
    ctx.workspace_session.is_none()
}

struct GraphCall {
    action: Action,
    raw_path: String,
    /// The SHA-256 of the version the handle `graph` names, when it is a handle.
    handle_sha256: Option<String>,
    args: Args,
    ops: Vec<PatchOp>,
    against: Against,
    target: OnceLock<Target>,
}

impl GraphCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let action = input
            .get(ACTION_FIELD)
            .and_then(Value::as_str)
            .and_then(Action::named)
            .ok_or_else(|| invalid(UNKNOWN_ACTION))?;
        let (raw_path, handle_sha256) = match action {
            Action::Create => (text(input, PATH_FIELD, action)?, None),
            _ => graph_ref(input.get(GRAPH_FIELD))?,
        };
        let args: Args = serde_json::from_value(input.clone())
            .map_err(|error| {
                invalid(format!(
                    "graph.{0} got an argument it cannot read ({error}). Check the types in help(\"graph.{0}\")",
                    action.name()
                ))
            })?;
        let ops = match action {
            Action::Patch => ops(input.get(OPS_FIELD))?,
            _ => Vec::new(),
        };
        let missing = match action {
            Action::Get | Action::Neighbors | Action::Evidence => {
                args.ids.is_empty().then_some("ids")
            }
            Action::Paths => (args.from.is_none() || args.to.is_none()).then_some("from and to"),
            Action::Facts => args.id.is_none().then_some("id"),
            Action::Query => args.gql.is_none().then_some("gql"),
            _ => None,
        };
        if let Some(field) = missing {
            return Err(invalid(format!(
                "graph.{} needs {field}. Pass {field} with the call",
                action.name()
            )));
        }
        if action == Action::Patch && args.base.is_none() && handle_sha256.is_none() {
            return Err(invalid(NO_BASE));
        }
        Ok(Self {
            action,
            raw_path,
            handle_sha256,
            ops,
            against: match action {
                Action::Diff => Against::parse(input.get(AGAINST_FIELD))?,
                _ => Against::Revision(DEFAULT_AGAINST.to_owned()),
            },
            args,
            target: OnceLock::new(),
        })
    }

    /// The call's target, settled off the executor the first time it is asked for.
    async fn target(&self, ctx: &ToolContext) -> Result<&Target, ToolError> {
        if let Some(target) = self.target.get() {
            return Ok(target);
        }
        let cwd = ctx.permissions.project_cwd();
        let state = state_dir(ctx);
        let (raw, action, against) = (self.raw_path.clone(), self.action, self.against.clone());
        let target = smol::unblock(move || {
            let (path, shown) = locate(&raw, &cwd, state.as_ref())?;
            match (action, path.exists()) {
                (Action::Create, true) => return Err(refused(format!("{shown} {EXISTS}"))),
                (Action::Create, false) => {}
                (_, false) => {
                    return Err(ToolError::new(
                        ToolFailure::NotFound,
                        format!("{shown} {ABSENT}"),
                    ));
                }
                (_, true) => {}
            }
            let (other, objects) = match (action, &against) {
                (Action::Diff, Against::File(named)) => {
                    (Some(locate(named, &cwd, state.as_ref())?.0), Vec::new())
                }
                (Action::Diff, Against::Revision(_)) => {
                    (None, history(&path)?.object_sources().to_vec())
                }
                _ => (None, Vec::new()),
            };
            Ok::<_, ToolError>(Target {
                path,
                shown,
                other,
                objects,
            })
        })
        .await?;
        Ok(self.target.get_or_init(|| target))
    }

    /// Each file and folder the call reads, as permission checks see it.
    fn read_resources(&self) -> Vec<(PermissionResourceKind, PathBuf)> {
        let Some(target) = self.target.get() else {
            return Vec::new();
        };
        [Some(&target.path), target.other.as_ref()]
            .into_iter()
            .flatten()
            .map(|path| (PermissionResourceKind::File, path.clone()))
            .chain(
                target
                    .objects
                    .iter()
                    .map(|folder| (PermissionResourceKind::Directory, folder.clone())),
            )
            .collect()
    }

    async fn run(&self, ctx: &ToolContext, target: &Target) -> Result<(Value, String), ToolError> {
        let cancel = ctx.cancel.clone();
        let stop: Stop = Arc::new(move || cancel.is_cancelled());
        let value = match self.action {
            Action::Create => {
                let bytes = graphs::from_preset(
                    self.args.preset.as_deref().unwrap_or(DEFAULT_PRESET),
                    self.args.title.as_deref(),
                )
                .map_err(graph_error)?;
                let path = target.path.clone();
                let written = bytes.clone();
                smol::unblock(move || write_new(&path, &written)).await?;
                self.handle(ctx, target, &bytes)?
            }
            Action::Open => self.handle(ctx, target, &read_graph(&target.path)?)?,
            Action::Validate => validated(&read_graph(&target.path)?)?,
            Action::Diff => return self.diff(ctx, target).await,
            Action::Patch => self.patch(ctx, target, stop).await?,
            _ => {
                let read = self.read().ok_or_else(|| {
                    ToolError::new(
                        ToolFailure::Other,
                        format!("graph.{} reads nothing", self.action.name()),
                    )
                })?;
                let graph = Graphs::shared()
                    .open(&target.path)
                    .await
                    .map_err(graph_error)?;
                answer_value(graph.read(read, stop).await.map_err(graph_error)?)?
            }
        };
        let text = value.to_string();
        Ok((value, text))
    }

    /// The engine read the call asks for, when it is one.
    fn read(&self) -> Option<Read> {
        let args = &self.args;
        let view = args.view.clone();
        Some(match self.action {
            Action::Schema => Read::Schema,
            Action::Get => Read::Get {
                ids: args.ids.clone(),
                view,
            },
            Action::Find => Read::Find(Find {
                type_name: args.type_name.clone(),
                text: args.text.clone(),
                conditions: args.conditions.clone(),
                order_by: args.order_by.clone(),
                descending: args.descending,
                view,
                window: args.window(),
            }),
            Action::Neighbors => Read::Neighbors(Neighbors {
                ids: args.ids.clone(),
                via: args.via.clone(),
                direction: args.direction,
                depth: args.depth.unwrap_or(DEFAULT_DEPTH),
                view,
                window: args.window(),
            }),
            Action::Paths => Read::Paths(Paths {
                from: args.from.clone().unwrap_or_default(),
                to: args.to.clone().unwrap_or_default(),
                via: args.via.clone(),
                direction: args.direction,
                max_hops: args.max_hops.unwrap_or(DEFAULT_MAX_HOPS),
                view,
                window: args.window(),
            }),
            Action::Evidence => Read::Evidence {
                ids: args.ids.clone(),
                predicate: args.predicate.clone(),
                view,
                window: args.window(),
            },
            Action::Claims => Read::Claims(Claims {
                subjects: args.subjects.clone(),
                predicate: args.predicate.clone(),
                include_retired: args.include_retired,
                view,
                window: args.window(),
            }),
            Action::Facts => Read::Facts {
                id: args.id.clone().unwrap_or_default(),
                view,
            },
            Action::Query => Read::Query {
                gql: args.gql.clone().unwrap_or_default(),
                params: args.params.clone(),
            },
            Action::Create | Action::Open | Action::Patch | Action::Validate | Action::Diff => {
                return None;
            }
        })
    }

    /// What `create` and `open` return: the file by its path and SHA-256, with its record count
    /// and what the validator says of it.
    fn handle(&self, ctx: &ToolContext, target: &Target, bytes: &[u8]) -> Result<Value, ToolError> {
        let document = graphs::parse(bytes).map_err(graph_error)?;
        let warnings: Vec<String> = validate(&document, Instant::now())
            .iter()
            .take(MAX_WARNINGS)
            .map(ToString::to_string)
            .collect();
        Ok(json!({
            PATH_FIELD: target.shown,
            SHA256_FIELD: keep(ctx, bytes),
            "records": document.records().len(),
            "warnings": warnings,
        }))
    }

    async fn patch(
        &self,
        ctx: &ToolContext,
        target: &Target,
        stop: Stop,
    ) -> Result<Value, ToolError> {
        let base = self
            .args
            .base
            .clone()
            .or_else(|| self.handle_sha256.clone())
            .ok_or_else(|| refused(NO_BASE))?;
        let writer = ctx.session_id.as_ref().map_or_else(
            || UNSAVED_WRITER.to_owned(),
            |session| format!("{SESSION_WRITER}{}", session.id()),
        );
        let graph = Graphs::shared()
            .open(&target.path)
            .await
            .map_err(graph_error)?;
        let patched = graph
            .patch(
                Patch {
                    base,
                    ops: self.ops.clone(),
                    writer,
                },
                stop,
            )
            .await
            .map_err(graph_error)?;
        if let Ok(bytes) = read_graph(&target.path)
            && graphs::sha256(&bytes) == patched.sha256
        {
            keep(ctx, &bytes);
        }
        Ok(json!({
            PATH_FIELD: target.shown,
            SHA256_FIELD: patched.sha256,
            "written": patched.written,
            "removed": patched.removed,
            "warnings": patched.warnings,
        }))
    }

    /// What changed in the graph since `against`, as one line per change, fenced: the text quotes
    /// the file.
    async fn diff(&self, ctx: &ToolContext, target: &Target) -> Result<(Value, String), ToolError> {
        let kept = match &self.against {
            Against::Version(sha256) => Some(kept_version(ctx, sha256)?),
            Against::File(_) | Against::Revision(_) => None,
        };
        let (against, target_for_read) = (self.against.clone(), target.clone());
        let (old, new) = smol::unblock(move || {
            let new = read_graph(&target_for_read.path)?;
            let old = match &against {
                Against::Version(_) => kept,
                Against::File(_) => target_for_read
                    .other
                    .as_deref()
                    .map(read_graph)
                    .transpose()?,
                Against::Revision(revision) => {
                    at_revision(&target_for_read.path, revision, &target_for_read.objects)?
                }
            };
            Ok::<_, ToolError>((old, new))
        })
        .await?;
        let new = graphs::parse(&new).map_err(graph_error)?;
        let shown_against = match old {
            Some(_) => self.against.shown().to_owned(),
            None => format!("{} {NOT_IN_REVISION}", self.against.shown()),
        };
        let old = match old {
            Some(old) => graphs::parse(&old).map_err(graph_error)?,
            None => Document::new(new.manifest().clone(), Vec::new())
                .map_err(|duplicate| refused(duplicate.to_string()))?,
        };
        let diff = Diff::new(&old, &new);
        let changes = diff.manifest().len() + diff.records().len();
        let text = fenced(&format!(
            "{changes} changes in {} since {shown_against}\n{}",
            target.shown,
            capped(&diff.render())
        ));
        let value = json!({
            PATH_FIELD: target.shown,
            AGAINST_FIELD: self.against.shown(),
            "untrusted": true,
            "summary": text,
            "changes": changes,
        });
        Ok((value, text))
    }
}

impl ToolInvocation for GraphCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(format!(
            "{} {}",
            self.action.name(),
            relative_path(&self.raw_path, root)
        )))
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        match (self.action.writes(), self.target.get()) {
            (true, Some(target)) => vec![target.path.clone()],
            _ => Vec::new(),
        }
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        match self.action.writes() {
            true => Vec::new(),
            false => self
                .read_resources()
                .into_iter()
                .filter(|(kind, _)| *kind == PermissionResourceKind::File)
                .map(|(_, path)| path)
                .collect(),
        }
    }

    fn plan_mode_access(&self) -> PlanModeAccess {
        match self.action.writes() {
            true => PlanModeAccess::Refused,
            false => PlanModeAccess::ReadOnly,
        }
    }

    fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
        match self.action.writes() {
            true => registered,
            false => ToolEffect::ReadOnly,
        }
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        let scopes = self.target.get().map(|_| scopes(&self.read_resources()));
        Box::pin(future::ready(scopes))
    }

    /// A write asks as a file write does, through the scopes. A read asks to read each file it
    /// reads, and a diff with a revision each place the repository reads its objects from.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if !available(ctx) {
                return Err(ToolError::new(ToolFailure::Other, UNAVAILABLE));
            }
            self.target(ctx).await?;
            if self.action.writes() {
                return Ok(None);
            }
            let cwd = ctx.permissions.project_cwd();
            let read = self.read_resources();
            let resources = read
                .iter()
                .map(|(kind, path)| {
                    filesystem_permission_resource(
                        kind.clone(),
                        path,
                        PermissionResourceAccess::Read,
                        &cwd,
                    )
                })
                .collect();
            Ok(Some(
                PermissionIntent::new(scopes(&read), resources, PermissionRisk::Low)
                    .with_authority(PermissionAuthorityProfile::Filesystem {
                        input_pointers: Vec::new(),
                    }),
            ))
        })
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let target = match self.target(ctx).await {
                Ok(target) => target.clone(),
                Err(error) => return ToolExecResult::failed(error.failure, error.message),
            };
            match self.run(ctx, &target).await {
                Ok((value, text)) => {
                    if let Some(hosted) = &ctx.hosted {
                        hosted.offer(value);
                    }
                    let written = self
                        .action
                        .writes()
                        .then(|| target.path.display().to_string());
                    ToolExecResult::from(Ok(ToolOutput::Plain(TextOutput::from(text))))
                        .with_written_path(written)
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

fn invalid(message: impl Into<String>) -> ParseError {
    ParseError::custom(message.into())
}

fn refused(message: impl Into<String>) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message.into())
}

fn text(input: &Value, field: &str, action: Action) -> Result<String, ParseError> {
    input
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| {
            invalid(format!(
                "graph.{} needs {field}. Pass {field} with the call",
                action.name()
            ))
        })
}

/// The path and version a `graph` argument names: a path, or a handle an earlier call returned.
fn graph_ref(value: Option<&Value>) -> Result<(String, Option<String>), ParseError> {
    match value {
        Some(Value::String(path)) => Ok((path.clone(), None)),
        Some(Value::Object(handle)) => {
            let path = handle
                .get(PATH_FIELD)
                .and_then(Value::as_str)
                .ok_or_else(|| invalid(GRAPH_SHAPE))?;
            let sha256 = handle
                .get(SHA256_FIELD)
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok((path.to_owned(), sha256))
        }
        _ => Err(invalid(GRAPH_SHAPE)),
    }
}

/// A patch's ops, each refused by its place in the list with the shapes an op takes.
fn ops(value: Option<&Value>) -> Result<Vec<PatchOp>, ParseError> {
    let Some(Value::Array(ops)) = value else {
        return Err(invalid(
            "graph.patch needs ops. Pass a list of {op: \"upsert\", kind, id, fields} and {op: \"remove\", id}",
        ));
    };
    ops.iter()
        .enumerate()
        .map(|(index, op)| {
            serde_json::from_value(op.clone()).map_err(|error| {
                invalid(format!(
                    "ops[{index}] is not a patch op ({error}). Write {{op: \"upsert\", kind, id, fields}} or {{op: \"remove\", id}}"
                ))
            })
        })
        .collect()
}

fn is_sha256(text: &str) -> bool {
    text.len() == HEX_DIGITS
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn is_graph_file(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == EXTENSION)
}

fn state_dir(ctx: &ToolContext) -> Option<StateDir> {
    ctx.tool_output_store
        .as_deref()
        .map(|outputs| outputs.state_dir().clone())
}

/// The canonical path `raw` names from `cwd`, and how results name it: `private:<name>` in the
/// project's private folder, else a path as the session shows it.
fn locate(raw: &str, cwd: &Path, state: Option<&StateDir>) -> Result<(PathBuf, String), ToolError> {
    let (named, shown) = match raw.strip_prefix(PRIVATE_PREFIX) {
        Some(name) => {
            let mut parts = Path::new(name).components();
            let plain = matches!(
                (parts.next(), parts.next()),
                (Some(Component::Normal(_)), None)
            );
            if !plain {
                return Err(refused(format!("{raw} {PRIVATE_NAME}")));
            }
            let state = state.ok_or_else(|| refused(NO_STATE))?;
            let folder = project_graphs_dir(state, cwd)
                .map_err(|error| ToolError::new(ToolFailure::Other, error.to_string()))?;
            (folder.join(name), raw.to_owned())
        }
        None => {
            let named = resolve_path(raw, cwd).map_err(refused)?;
            let shown = relative_path(&named, cwd);
            (PathBuf::from(named), shown)
        }
    };
    if !is_graph_file(&named) {
        return Err(refused(format!("{raw} {NOT_CGRAPH}")));
    }
    let path =
        incremental_canonicalize(&named).ok_or_else(|| refused(format!("{raw} {UNRESOLVED}")))?;
    Ok((path, shown))
}

fn scopes(read: &[(PermissionResourceKind, PathBuf)]) -> PermissionScopes {
    PermissionScopes {
        scopes: read
            .iter()
            .map(|(_, path)| path.display().to_string())
            .collect(),
        ..PermissionScopes::default()
    }
}

/// The file at `path`, refused past the size cap before it is read.
fn read_graph(path: &Path) -> Result<Vec<u8>, ToolError> {
    let io = |error: io::Error| {
        graph_error(GraphError::Io {
            path: path.display().to_string(),
            reason: error.to_string(),
        })
    };
    let size = fs::metadata(path).map_err(io)?.len();
    if size > SIZE_CAP_BYTES as u64 {
        return Err(graph_error(GraphError::TooLarge {
            what: path.display().to_string(),
            size,
            limit: SIZE_CAP_BYTES as u64,
        }));
    }
    fs::read(path).map_err(io)
}

/// Writes `bytes` to `path`, which must not exist yet.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    let io = |error: io::Error| {
        graph_error(GraphError::Io {
            path: path.display().to_string(),
            reason: error.to_string(),
        })
    };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io)?;
    file.write_all(bytes).map_err(io)?;
    file.sync_all().map_err(io)
}

/// Keeps `bytes` as a version this session's calls returned, so a later diff can compare with it,
/// and returns its SHA-256.
fn keep(ctx: &ToolContext, bytes: &[u8]) -> String {
    let sha256 = graphs::sha256(bytes);
    match store_for(ctx.tool_output_store.as_deref()).map(|store| store.put(bytes)) {
        Some(Ok(_)) => ctx.code.keep_graph_version(&sha256),
        Some(Err(error)) => warn!(%error, %sha256, "a graph version was not kept for diffs"),
        None => {}
    }
    sha256
}

/// The bytes of the version `sha256` that an earlier call of this session kept.
fn kept_version(ctx: &ToolContext, sha256: &str) -> Result<Vec<u8>, ToolError> {
    let not_kept = || refused(format!("{sha256} {NOT_KEPT}"));
    if !ctx.code.has_graph_version(sha256) {
        return Err(not_kept());
    }
    let store = store_for(ctx.tool_output_store.as_deref()).ok_or_else(not_kept)?;
    let version: MediaHash = sha256.parse().map_err(|_| not_kept())?;
    let bytes = read_graph(&store.path(&version)).map_err(|_| not_kept())?;
    match graphs::sha256(&bytes) == sha256 {
        true => Ok(bytes),
        false => Err(not_kept()),
    }
}

/// What `validate` returns: whether the file loads and passes, and its diagnostics.
fn validated(bytes: &[u8]) -> Result<Value, ToolError> {
    let document = graphs::parse(bytes).map_err(graph_error)?;
    let diagnostics = validate(&document, Instant::now());
    let listed: Vec<Value> = diagnostics
        .iter()
        .take(MAX_DIAGNOSTICS)
        .map(|diagnostic| {
            json!({
                "blocking": diagnostic.blocking,
                "code": diagnostic.code.to_string(),
                "record": diagnostic.record,
                "field": diagnostic.field,
                "message": diagnostic.message,
            })
        })
        .collect();
    Ok(json!({
        SHA256_FIELD: graphs::sha256(bytes),
        "valid": !diagnostics.iter().any(|diagnostic| diagnostic.blocking),
        "total": diagnostics.len(),
        "diagnostics": listed,
    }))
}

/// A read's answer as the snippet receives it.
fn answer_value(answer: Answer) -> Result<Value, ToolError> {
    let value = match answer {
        Answer::Records { page, missing } => {
            let mut value = serde_json::to_value(page);
            if let Ok(Value::Object(fields)) = &mut value {
                fields.insert(MISSING_FIELD.to_owned(), json!(missing));
            }
            value
        }
        Answer::Schema(schema) => serde_json::to_value(schema),
        Answer::Hops(page) => serde_json::to_value(page),
        Answer::Paths(page) => serde_json::to_value(page),
        Answer::Evidence(page) => serde_json::to_value(page),
        Answer::Claims(page) => serde_json::to_value(page),
        Answer::Facts(page) => serde_json::to_value(page),
        Answer::Query(result) => serde_json::to_value(result),
        Answer::Stats(stats) => serde_json::to_value(stats),
        other => {
            return Err(ToolError::new(
                ToolFailure::Other,
                format!("the graph engine answered a read with {other:?}"),
            ));
        }
    };
    value.map_err(|error| ToolError::new(ToolFailure::Other, error.to_string()))
}

/// The first [`MAX_DIFF_LINES`] lines of `text`, within [`MAX_DIFF_BYTES`], and a count of the
/// rest.
fn capped(text: &str) -> String {
    let mut kept = String::new();
    let mut lines = text.lines().enumerate();
    for (shown, line) in lines.by_ref() {
        if shown == MAX_DIFF_LINES || kept.len() + line.len() + 1 > MAX_DIFF_BYTES {
            let left = 1 + lines.count();
            return format!("{kept}{left} {MORE_CHANGES}");
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

fn graph_error(error: GraphError) -> ToolError {
    let failure = match &error {
        GraphError::Cancelled => ToolFailure::Cancelled,
        GraphError::TimeLimit(_) | GraphError::QueryTimeout(_) => ToolFailure::Timeout,
        GraphError::Io { .. }
        | GraphError::EngineFailed(_)
        | GraphError::Busy
        | GraphError::Restart
        | GraphError::MemoryLimit(_)
        | GraphError::StackOverflow => ToolFailure::Other,
        _ => ToolFailure::InvalidInput,
    };
    ToolError::new(failure, error.to_string())
}

#[cfg(test)]
mod tests {
    use caudra_config::{Effect, Feature, FeatureFlags, PermissionRule, ToolKey};
    use caudra_storage::tool_outputs::ToolOutputStore;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::code::gateway::builtin_modules;
    use crate::code::hosted::HostedCall;
    use crate::code::js::JsRunner;
    use crate::code::names::GRAPH_MODULE;
    use crate::code::output::{CodeCallStatus, CodeOutcome};
    use crate::code::runner::install;
    use crate::tools::CODE_TOOL_NAME;
    use crate::tools::native::code::{CODE_FIELD, TIMEOUT_FIELD};
    use crate::tools::test_support::stub_ctx_in;
    use crate::types::ToolDoneEvent;

    const DEPS: &str = "deps.cgraph";
    const PRIVATE_DEPS: &str = "private:deps.cgraph";
    const STATE: &str = "state";
    const CALL_ID: &str = "graph-call";
    const CODE_CALL_ID: &str = "code-call";
    const SNIPPET_SECS: u64 = 60;
    const SERDE: &str = "o_serde";
    /// Lines of a diff past what its summary shows.
    const LEFT_OUT: usize = 50;
    /// Creates a graph from a preset, patches it with typed ops, reads it now and before the
    /// patch was recorded, and diffs it against the version `create` returned.
    const FLOW: &str = r#"const g = await graph.create("deps.cgraph", { preset: "software" });
const ops: graph.PatchOp[] = [
  { op: "upsert", id: "o_app", fields: { label: "app", types: ["t:software/Crate"] } },
  { op: "upsert", id: "o_serde", fields: { label: "serde", types: ["t:software/Library"], props: { "p:software/version": "1.0.228" } } },
  { op: "upsert", kind: "link", fields: { from: "o_app", to: "o_serde", type: "lt:software/depends_on" } },
];
const next = await graph.patch(g, ops);
const libraries = await graph.find(next, { type: "Library" });
const before = await graph.find(next, { type: "Library", view: { known_at: "2000-01-01" } });
const deps = await graph.neighbors(next, ["o_app"], { direction: "out", view: { include_proposed: true } });
const diff = await graph.diff(next, g);
return {
  written: next.written.length,
  found: libraries.items.map((item) => item.record.id),
  before: before.total,
  ends: deps.items.map((hop) => hop.end),
  changes: diff.changes,
  summary: diff.summary,
};"#;

    struct Project {
        _dir: TempDir,
        root: PathBuf,
        ctx: ToolContext,
    }

    impl Project {
        fn new() -> Self {
            Self::under(Vec::new(), FeatureFlags::NONE.with(Feature::Graphs))
        }

        fn under(rules: Vec<PermissionRule>, features: FeatureFlags) -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let state = StateDir::from_path(root.join(STATE));
            let mut ctx = stub_ctx_in(&root, rules);
            ctx.config.features = features;
            crate::tools::native::register(&ctx.registry, features).unwrap();
            ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state)));
            Self {
                _dir: dir,
                root,
                ctx,
            }
        }

        fn dispatched(&self, input: Value) -> ToolDoneEvent {
            let mut ctx = self.ctx.clone();
            ctx.hosted = Some(HostedCall::new(NAME, input[ACTION_FIELD].to_string()));
            smol::block_on(tool_dispatch::run(
                &ctx.registry,
                None,
                CALL_ID.to_owned(),
                NAME,
                &input,
                &ctx,
                Emit::Silent,
            ))
        }

        fn snippet(&self, snippet: &str) -> ToolDoneEvent {
            install(Arc::new(JsRunner::default()));
            smol::block_on(tool_dispatch::run(
                &self.ctx.registry,
                None,
                CODE_CALL_ID.to_owned(),
                CODE_TOOL_NAME,
                &json!({CODE_FIELD: snippet, TIMEOUT_FIELD: SNIPPET_SECS}),
                &self.ctx,
                Emit::Silent,
            ))
        }
    }

    fn deny(scope: &str) -> PermissionRule {
        PermissionRule {
            tool: ToolKey::native(NAME),
            scope: Some(scope.to_owned()),
            effect: Effect::Deny,
        }
    }

    fn answer(done: &ToolDoneEvent) -> Value {
        let ToolOutput::Plain(output) = &done.output else {
            panic!("plain text, got {:?}", done.output);
        };
        serde_json::from_str(&output.text).unwrap()
    }

    #[test]
    fn a_preset_graph_patched_in_a_snippet_reads_by_view_and_diffs_against_its_first_version() {
        let project = Project::new();
        let done = project.snippet(FLOW);
        let ToolOutput::Code(run) = &done.output else {
            panic!("a code card, got {:?}", done.output);
        };
        assert_eq!(run.outcome, CodeOutcome::Completed, "{run:?}");
        assert!(
            run.calls
                .iter()
                .all(|call| call.status == CodeCallStatus::Success),
            "{run:?}"
        );
        let result: Value = serde_json::from_str(run.result.as_deref().unwrap()).unwrap();
        assert_eq!(result["written"], json!(3));
        assert_eq!(result["found"], json!([SERDE]));
        assert_eq!(result["before"], json!(0));
        assert_eq!(result["ends"], json!([SERDE]));
        assert_eq!(result["changes"], json!(3));
        assert!(
            result["summary"].as_str().unwrap().contains(SERDE),
            "{result}"
        );
    }

    #[test]
    fn a_private_graph_lives_in_the_state_directory_under_its_private_name() {
        let project = Project::new();
        let done = project.dispatched(json!({"action": "create", "path": PRIVATE_DEPS}));
        assert!(!done.is_error, "{:?}", done.output);
        assert_eq!(answer(&done)[PATH_FIELD], json!(PRIVATE_DEPS));
        let state = StateDir::from_path(project.root.join(STATE));
        let folder = project_graphs_dir(&state, &project.root).unwrap();
        assert!(folder.join(DEPS).exists());
        assert!(!project.root.join(DEPS).exists());
        let opened = project.dispatched(json!({"action": "open", "graph": PRIVATE_DEPS}));
        assert_eq!(answer(&opened)[SHA256_FIELD], answer(&done)[SHA256_FIELD]);
    }

    #[test]
    fn create_never_overwrites() {
        let project = Project::new();
        fs::write(project.root.join(DEPS), b"mine").unwrap();
        let done = project.dispatched(json!({"action": "create", "path": DEPS}));
        assert!(done.is_error);
        assert_eq!(fs::read(project.root.join(DEPS)).unwrap(), b"mine");
    }

    #[test]
    fn a_patch_against_a_stale_version_writes_nothing() {
        let project = Project::new();
        let created = answer(&project.dispatched(json!({"action": "create", "path": DEPS})));
        let op = json!([{"op": "upsert", "id": SERDE, "fields": {"label": "serde"}}]);
        let first = project.dispatched(json!({"action": "patch", "graph": created, "ops": op}));
        assert!(!first.is_error, "{:?}", first.output);
        let written = fs::read(project.root.join(DEPS)).unwrap();
        let stale = project.dispatched(json!({"action": "patch", "graph": created, "ops": op}));
        assert!(stale.is_error);
        assert_eq!(fs::read(project.root.join(DEPS)).unwrap(), written);
    }

    #[test_case(json!({"action": "create", "path": DEPS}) ; "a_create")]
    #[test_case(json!({"action": "open", "graph": DEPS}) ; "an_open")]
    fn a_call_on_a_path_the_rules_deny_is_refused(input: Value) {
        let project = Project::under(vec![deny(DEPS)], FeatureFlags::NONE.with(Feature::Graphs));
        let existing = input[ACTION_FIELD] != json!("create");
        let blank = graphs::from_preset(DEFAULT_PRESET, None).unwrap();
        if existing {
            fs::write(project.root.join(DEPS), &blank).unwrap();
        }
        let done = project.dispatched(input);
        assert!(done.is_error, "{:?}", done.output);
        assert_eq!(project.root.join(DEPS).exists(), existing);
    }

    #[test_case(FeatureFlags::NONE, false ; "off")]
    #[test_case(FeatureFlags::NONE.with(Feature::Graphs), true ; "on")]
    fn a_run_has_the_graph_module_only_while_its_experiment_is_on(
        features: FeatureFlags,
        present: bool,
    ) {
        let project = Project::under(Vec::new(), features);
        let modules = builtin_modules(&project.ctx);
        assert_eq!(
            modules
                .iter()
                .any(|module| module.doc().namespace == GRAPH_MODULE),
            present
        );
    }

    #[test]
    fn a_long_diff_keeps_its_first_lines_and_counts_the_rest() {
        let text: String = (0..MAX_DIFF_LINES + LEFT_OUT)
            .map(|line| format!("o_{line}\n"))
            .collect();
        let shown = capped(&text);
        assert_eq!(shown.lines().count(), MAX_DIFF_LINES + 1);
        assert!(
            shown.ends_with(&format!("{LEFT_OUT} {MORE_CHANGES}")),
            "{shown}"
        );
    }

    #[test_case("private:a/b.cgraph" ; "a_folder")]
    #[test_case("private:../b.cgraph" ; "a_parent")]
    #[test_case("notes.txt" ; "another_extension")]
    fn a_path_that_names_no_graph_file_is_refused(raw: &str) {
        let project = Project::new();
        let done = project.dispatched(json!({"action": "create", "path": raw}));
        assert!(done.is_error, "{:?}", done.output);
    }
}
