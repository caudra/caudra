//! `graph`: `.cgraph` graph files a `code` snippet creates, reads and patches through the `graph`
//! module. Reads go to the file's engine ([`crate::code::graph`]), and a patch is checked and
//! written atomically there.
//!
//! A graph lives in the project, or under `private:` in the project's own folder in Caudra's
//! state directory. `create` and `patch` ask as a file write does, for the file they write, and
//! every other call asks to read each file it reads, so a file tool's rules hold graphs too.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::future;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

use caudra_files::scm::engine::Checked;
use caudra_graph::{Instant, SIZE_CAP_BYTES, validate};
use caudra_storage::StateDir;
use caudra_storage::media::{MediaHash, StoredMedia};
use caudra_storage::paths::incremental_canonicalize;
use caudra_storage::projects::project_graphs_dir;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use tracing::warn;

use crate::code::graph::protocol::{
    Answer, Claims, DEFAULT_DEPTH, DEFAULT_MAX_HOPS, Decision, Direction, Find, Neighbors, Patch,
    PatchOp, Paths, Proposal, Propose, Queue, Read, Resolve, Review, Reviewable, Screened, View,
    Window,
};
use crate::code::graph::screening::Screener;
use crate::code::graph::{
    self as graphs, GraphAction, GraphError, GraphOutput, GraphSize, Graphs, ReviewCounts, Stop,
};
use crate::media::store_for;
use crate::media_diff::{Counts, fenced, graph as graph_diff};
use crate::permissions::{
    PermissionAuthorityProfile, PermissionResourceAccess, PermissionResourceKind, PermissionRisk,
    filesystem_permission_resource,
};
use crate::tools::native::media_diff_call::{at_revision, repository_of};
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure,
    ToolInvocation,
};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext, relative_path, resolve_path};
use crate::types::ToolOutput;

pub const NAME: &str = "graph";
pub const DESCRIPTION: &str =
    "Creates, reads and patches .cgraph graph files for the `graph` module of the `code` tool.";
pub const EXPERIMENT_OFF: &str = "graph is unavailable because the `graphs` experiment is off. Set `graphs = true` under [experimental] in caudra.toml to turn it on";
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
const ACTION_FIELD: &str = "action";
const GRAPH_FIELD: &str = "graph";
const PATH_FIELD: &str = "path";
const SHA256_FIELD: &str = "sha256";
const AGAINST_FIELD: &str = "against";
const OPS_FIELD: &str = "ops";
const RECORDS_FIELD: &str = "records";
const DECISIONS_FIELD: &str = "decisions";
const WRITTEN_FIELD: &str = "written";
const UNCHANGED_FIELD: &str = "unchanged";
const WARNINGS_FIELD: &str = "warnings";
const TOOL_USE_ID_FIELD: &str = "tool_use_id";
const MISSING_FIELD: &str = "missing";
const COUNTS_FIELD: &str = "counts";
const UNKNOWN_ACTION: &str = "action names no graph call. Use one of create, open, schema, get, find, neighbors, paths, evidence, claims, facts, query, resolve, queue, patch, propose, review, validate or diff";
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
const NO_BASE: &str =
    "needs the sha256 of the version it changes. Pass the handle graph.open returned, or pass base";
const PROPOSAL_SHAPE: &str = "{kind: \"object\" | \"link\" | \"claim\" | \"source\", id?, fields}";
const DECISION_SHAPE: &str =
    "{target, verdict: \"accept\" | \"reject\" | \"dispute\" | \"reopen\", reason?}";
const NOT_KEPT: &str = "is not a version an earlier graph call in this session returned. Diff against a git revision or another file";

/// Every field a call may carry besides `action`, `graph`, `path`, `ops` and `against`, as the
/// `graph` module names them. A field the snippet passes as `null` is left out.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Args {
    preset: Option<String>,
    title: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    ids: Vec<String>,
    #[serde(rename = "type")]
    type_name: Option<String>,
    text: Option<String>,
    #[serde(rename = "where", deserialize_with = "null_as_default")]
    conditions: Map<String, Value>,
    order_by: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    descending: bool,
    #[serde(deserialize_with = "null_as_default")]
    view: View,
    limit: Option<usize>,
    offset: Option<usize>,
    #[serde(deserialize_with = "null_as_default")]
    via: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    direction: Direction,
    depth: Option<usize>,
    from: Option<String>,
    to: Option<String>,
    max_hops: Option<usize>,
    predicate: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    subjects: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    include_retired: bool,
    id: Option<String>,
    gql: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    params: Map<String, Value>,
    base: Option<String>,
    label: Option<String>,
    context: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    kinds: Vec<Reviewable>,
    #[serde(deserialize_with = "null_as_default")]
    texts: BTreeMap<String, String>,
    reason: Option<String>,
    screen: Option<bool>,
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
    /// The repository holding the file and where it reads its objects from, for a diff with a
    /// revision.
    repository: Option<Checked>,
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
        let actions: Vec<&str> = GraphAction::ALL
            .iter()
            .map(|action| action.name())
            .collect();
        let strings = json!({"type": "array", "items": {"type": "string"}});
        let review = json!({
            "label": {"type": "string"},
            "context": {"type": "string"},
            "kinds": {"type": "array", "items": {"type": "string", "enum": ["object", "link", "claim"]}},
            RECORDS_FIELD: {"type": "array", "items": {"type": "object"}},
            "texts": {"type": "object"},
            "reason": {"type": "string"},
            "screen": {"type": "boolean"},
            DECISIONS_FIELD: {"type": "array", "items": {"type": "object"}},
        });
        let mut schema = json!({"type": "object", "properties": {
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
        }, "required": [ACTION_FIELD], "additionalProperties": false});
        if let (Some(properties), Value::Object(review)) =
            (schema["properties"].as_object_mut(), review)
        {
            properties.extend(review);
        }
        schema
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
    action: GraphAction,
    raw_path: String,
    /// The SHA-256 of the version the handle `graph` names, when it is a handle.
    handle_sha256: Option<String>,
    args: Args,
    ops: Vec<PatchOp>,
    records: Vec<Proposal>,
    decisions: Vec<Decision>,
    against: Against,
    target: OnceLock<Target>,
}

impl GraphCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let action = input
            .get(ACTION_FIELD)
            .and_then(Value::as_str)
            .and_then(GraphAction::named)
            .ok_or_else(|| invalid(UNKNOWN_ACTION))?;
        let (raw_path, handle_sha256) = match action {
            GraphAction::Create => (text(input, PATH_FIELD, action)?, None),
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
            GraphAction::Patch => ops(input.get(OPS_FIELD))?,
            _ => Vec::new(),
        };
        let records = match action {
            GraphAction::Propose => {
                listed(input.get(RECORDS_FIELD), RECORDS_FIELD, PROPOSAL_SHAPE)?
            }
            _ => Vec::new(),
        };
        let decisions = match action {
            GraphAction::Review => {
                listed(input.get(DECISIONS_FIELD), DECISIONS_FIELD, DECISION_SHAPE)?
            }
            _ => Vec::new(),
        };
        let missing = match action {
            GraphAction::Get | GraphAction::Neighbors | GraphAction::Evidence => {
                args.ids.is_empty().then_some("ids")
            }
            GraphAction::Paths => {
                (args.from.is_none() || args.to.is_none()).then_some("from and to")
            }
            GraphAction::Facts => args.id.is_none().then_some("id"),
            GraphAction::Query => args.gql.is_none().then_some("gql"),
            GraphAction::Resolve => args.label.is_none().then_some("label"),
            _ => None,
        };
        if let Some(field) = missing {
            return Err(invalid(format!(
                "graph.{} needs {field}. Pass {field} with the call",
                action.name()
            )));
        }
        if action.writes()
            && action != GraphAction::Create
            && args.base.is_none()
            && handle_sha256.is_none()
        {
            return Err(invalid(format!("graph.{} {NO_BASE}", action.name())));
        }
        Ok(Self {
            action,
            raw_path,
            handle_sha256,
            ops,
            records,
            decisions,
            against: match action {
                GraphAction::Diff => Against::parse(input.get(AGAINST_FIELD))?,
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
        let cancel = ctx.cancel.clone();
        let target = smol::unblock(move || {
            let (path, shown) = locate(&raw, &cwd, state.as_ref())?;
            match (action, path.exists()) {
                (GraphAction::Create, true) => return Err(refused(format!("{shown} {EXISTS}"))),
                (GraphAction::Create, false) => {}
                (_, false) => {
                    return Err(ToolError::new(
                        ToolFailure::NotFound,
                        format!("{shown} {ABSENT}"),
                    ));
                }
                (_, true) => {}
            }
            let (other, repository) = match (action, &against) {
                (GraphAction::Diff, Against::File(named)) => {
                    (Some(locate(named, &cwd, state.as_ref())?.0), None)
                }
                (GraphAction::Diff, Against::Revision(_)) => {
                    (None, Some(repository_of(&path, &|| cancel.is_cancelled())?))
                }
                _ => (None, None),
            };
            Ok::<_, ToolError>(Target {
                path,
                shown,
                other,
                repository,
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
                    .repository
                    .as_ref()
                    .and_then(Checked::object_sources)
                    .unwrap_or_default()
                    .iter()
                    .map(|folder| (PermissionResourceKind::Directory, folder.clone())),
            )
            .collect()
    }

    /// What the call answers the snippet with, and the card that tells the model and the user.
    async fn run(
        &self,
        ctx: &ToolContext,
        target: &Target,
    ) -> Result<(Value, GraphOutput), ToolError> {
        let cancel = ctx.cancel.clone();
        let stop: Stop = Arc::new(move || cancel.is_cancelled());
        match self.action {
            GraphAction::Create => {
                let bytes = graphs::from_preset(
                    self.args.preset.as_deref().unwrap_or(DEFAULT_PRESET),
                    self.args.title.as_deref(),
                )
                .map_err(graph_error)?;
                let path = target.path.clone();
                let written = bytes.clone();
                smol::unblock(move || write_new(&path, &written)).await?;
                self.handle(ctx, target, &bytes)
            }
            GraphAction::Open => self.handle(ctx, target, &read_graph(&target.path)?),
            GraphAction::Validate => self.validated(target, &read_graph(&target.path)?),
            GraphAction::Diff => self.diff(ctx, target).await,
            GraphAction::Patch => self.patch(ctx, target, stop).await,
            GraphAction::Propose => self.propose(ctx, target, stop).await,
            GraphAction::Review => self.review(ctx, target, stop).await,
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
                let answer = graph.read(read, stop).await.map_err(graph_error)?;
                let waiting = match &answer {
                    Answer::Queue(pending) => {
                        Some(pending.counts.objects + pending.counts.links + pending.counts.claims)
                    }
                    _ => None,
                };
                let value = answer_value(answer)?;
                let mut output = self.output(target, value.to_string());
                output.review = waiting.map(|waiting| ReviewCounts {
                    waiting,
                    ..ReviewCounts::default()
                });
                Ok((value, output))
            }
        }
    }

    /// A card for this call on `target` that tells the model `text`.
    fn output(&self, target: &Target, text: String) -> GraphOutput {
        GraphOutput::of(self.action, target.path.display().to_string(), text)
    }

    /// The engine read the call asks for, when it is one.
    fn read(&self) -> Option<Read> {
        let args = &self.args;
        let view = args.view.clone();
        Some(match self.action {
            GraphAction::Schema => Read::Schema,
            GraphAction::Get => Read::Get {
                ids: args.ids.clone(),
                view,
            },
            GraphAction::Find => Read::Find(Find {
                type_name: args.type_name.clone(),
                text: args.text.clone(),
                conditions: args.conditions.clone(),
                order_by: args.order_by.clone(),
                descending: args.descending,
                view,
                window: args.window(),
            }),
            GraphAction::Neighbors => Read::Neighbors(Neighbors {
                ids: args.ids.clone(),
                via: args.via.clone(),
                direction: args.direction,
                depth: args.depth.unwrap_or(DEFAULT_DEPTH),
                view,
                window: args.window(),
            }),
            GraphAction::Paths => Read::Paths(Paths {
                from: args.from.clone().unwrap_or_default(),
                to: args.to.clone().unwrap_or_default(),
                via: args.via.clone(),
                direction: args.direction,
                max_hops: args.max_hops.unwrap_or(DEFAULT_MAX_HOPS),
                view,
                window: args.window(),
            }),
            GraphAction::Evidence => Read::Evidence {
                ids: args.ids.clone(),
                predicate: args.predicate.clone(),
                include_retired: false,
                view,
                window: args.window(),
            },
            GraphAction::Claims => Read::Claims(Claims {
                subjects: args.subjects.clone(),
                predicate: args.predicate.clone(),
                include_retired: args.include_retired,
                view,
                window: args.window(),
            }),
            GraphAction::Facts => Read::Facts {
                id: args.id.clone().unwrap_or_default(),
                view,
            },
            GraphAction::Query => Read::Query {
                gql: args.gql.clone().unwrap_or_default(),
                params: args.params.clone(),
            },
            GraphAction::Resolve => Read::Resolve(Resolve {
                label: args.label.clone().unwrap_or_default(),
                type_name: args.type_name.clone(),
                context: args.context.clone(),
                view,
            }),
            GraphAction::Queue => Read::Queue(Queue {
                kinds: args.kinds.clone(),
                targets: args.ids.clone(),
                window: args.window(),
            }),
            GraphAction::Create
            | GraphAction::Open
            | GraphAction::Patch
            | GraphAction::Propose
            | GraphAction::Review
            | GraphAction::Validate
            | GraphAction::Diff => {
                return None;
            }
        })
    }

    /// What `create` and `open` return: the file by its path and SHA-256, with its record count
    /// and what the validator says of it.
    fn handle(
        &self,
        ctx: &ToolContext,
        target: &Target,
        bytes: &[u8],
    ) -> Result<(Value, GraphOutput), ToolError> {
        let document = graphs::parse(bytes).map_err(graph_error)?;
        let diagnostics = validate(&document, Instant::now());
        let warnings: Vec<String> = diagnostics
            .iter()
            .take(MAX_WARNINGS)
            .map(ToString::to_string)
            .collect();
        let media = keep(ctx, bytes);
        let value = json!({
            PATH_FIELD: target.shown,
            SHA256_FIELD: graphs::sha256(bytes),
            "records": document.records().len(),
            "warnings": warnings,
        });
        let mut output = self.output(target, value.to_string());
        output.media = media;
        output.size = Some(GraphSize::of(&document));
        output.list_problems(&diagnostics);
        Ok((value, output))
    }

    /// What `validate` returns: whether the file loads and passes, and its diagnostics.
    fn validated(&self, target: &Target, bytes: &[u8]) -> Result<(Value, GraphOutput), ToolError> {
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
        let value = json!({
            SHA256_FIELD: graphs::sha256(bytes),
            "valid": !diagnostics.iter().any(|diagnostic| diagnostic.blocking),
            "total": diagnostics.len(),
            "diagnostics": listed,
        });
        let mut output = self.output(target, value.to_string());
        output.size = Some(GraphSize::of(&document));
        output.list_problems(&diagnostics);
        Ok((value, output))
    }

    /// The `sha256` a write names as its base: `base`, else the handle's.
    fn base(&self) -> Result<String, ToolError> {
        self.args
            .base
            .clone()
            .or_else(|| self.handle_sha256.clone())
            .ok_or_else(|| refused(format!("graph.{} {NO_BASE}", self.action.name())))
    }

    /// Applies the ops. The card counts what changed from the version the patch started from,
    /// when the file still held it, to the version it wrote.
    async fn patch(
        &self,
        ctx: &ToolContext,
        target: &Target,
        stop: Stop,
    ) -> Result<(Value, GraphOutput), ToolError> {
        let base = self.base()?;
        let before = version(target, &base);
        let graph = Graphs::shared()
            .open(&target.path)
            .await
            .map_err(graph_error)?;
        let patched = graph
            .patch(
                Patch {
                    base,
                    ops: self.ops.clone(),
                    writer: writer(ctx),
                },
                stop,
            )
            .await
            .map_err(graph_error)?;
        let value = json!({
            PATH_FIELD: target.shown,
            SHA256_FIELD: patched.sha256,
            WRITTEN_FIELD: patched.written,
            "removed": patched.removed,
            WARNINGS_FIELD: patched.warnings,
        });
        let output = self.written(
            ctx,
            target,
            before,
            &patched.sha256,
            &patched.warnings,
            &value,
        );
        Ok((value, output))
    }

    /// Writes the records as proposed, then has the session's decision model judge the new
    /// entries unless the call opts out. A screening that fails leaves every entry waiting
    /// without a judgement, and the proposal stands.
    async fn propose(
        &self,
        ctx: &ToolContext,
        target: &Target,
        stop: Stop,
    ) -> Result<(Value, GraphOutput), ToolError> {
        let base = self.base()?;
        let before = version(target, &base);
        let graph = Graphs::shared()
            .open(&target.path)
            .await
            .map_err(graph_error)?;
        let propose = Propose {
            base,
            records: self.records.clone(),
            texts: self.args.texts.clone(),
            reason: self.args.reason.clone(),
            writer: writer(ctx),
        };
        let proposed = graph
            .propose(propose, stop.clone())
            .await
            .map_err(graph_error)?;
        let screened = match ctx.permissions.decisions() {
            Some(decisions) if self.args.screen.unwrap_or(true) => {
                let screener = Screener {
                    decisions,
                    context: ctx
                        .permissions
                        .decision_context(json!({TOOL_USE_ID_FIELD: ctx.tool_use_id})),
                    cancel: ctx.cancel.clone(),
                };
                screener
                    .screen(&graph, proposed.written.clone(), stop)
                    .await
                    .unwrap_or_else(|error| {
                        warn!(%error, path = %target.path.display(), "screening the proposed records failed, so they wait without a judgement");
                        Screened {
                            unanswered: proposed.written.clone(),
                            ..Screened::default()
                        }
                    })
            }
            _ => Screened::default(),
        };
        let sha256 = screened.sha256.clone().unwrap_or(proposed.sha256);
        let value = json!({
            PATH_FIELD: target.shown,
            SHA256_FIELD: sha256,
            WRITTEN_FIELD: proposed.written,
            "queued": proposed.queued,
            UNCHANGED_FIELD: proposed.unchanged,
            WARNINGS_FIELD: proposed.warnings,
            "screening": {
                "suggestions": screened.suggestions,
                "unanswered": screened.unanswered,
            },
        });
        let mut output = self.written(ctx, target, before, &sha256, &proposed.warnings, &value);
        output.review = Some(ReviewCounts {
            proposed: proposed.written.len(),
            suggested: screened.suggestions.len(),
            unchanged: proposed.unchanged.len(),
            ..ReviewCounts::default()
        });
        Ok((value, output))
    }

    /// Gives each target the status its decision names, through a new review.
    async fn review(
        &self,
        ctx: &ToolContext,
        target: &Target,
        stop: Stop,
    ) -> Result<(Value, GraphOutput), ToolError> {
        let base = self.base()?;
        let before = version(target, &base);
        let graph = Graphs::shared()
            .open(&target.path)
            .await
            .map_err(graph_error)?;
        let review = Review {
            base,
            decisions: self.decisions.clone(),
            writer: writer(ctx),
        };
        let reviewed = graph.review(review, stop).await.map_err(graph_error)?;
        let value = json!({
            PATH_FIELD: target.shown,
            SHA256_FIELD: reviewed.sha256,
            WRITTEN_FIELD: reviewed.written,
            UNCHANGED_FIELD: reviewed.unchanged,
            WARNINGS_FIELD: reviewed.warnings,
        });
        let mut output = self.written(
            ctx,
            target,
            before,
            &reviewed.sha256,
            &reviewed.warnings,
            &value,
        );
        output.review = Some(ReviewCounts {
            reviewed: reviewed.written.len(),
            unchanged: reviewed.unchanged.len(),
            ..ReviewCounts::default()
        });
        Ok((value, output))
    }

    /// The card of a write that left the version `sha256`, telling the model `value`: what
    /// changed from `before`, the version the write started from when the file still held it,
    /// and the warnings the write added.
    fn written(
        &self,
        ctx: &ToolContext,
        target: &Target,
        before: Option<Vec<u8>>,
        sha256: &str,
        warnings: &[String],
        value: &Value,
    ) -> GraphOutput {
        let after = version(target, sha256);
        let mut output = self.output(target, value.to_string());
        output.list_problems(warnings);
        if let Some(after) = &after {
            output.media = keep(ctx, after);
        }
        if let (Some(before), Some(after)) = (&before, &after) {
            output.before_media = stored(ctx, before);
            let (old, new) = (graphs::parse(before), graphs::parse(after));
            if let (Ok(old), Ok(new)) = (old, new) {
                output.size = Some(GraphSize::of(&new));
                output.changes = Some(graph_diff::counts(&old, &new));
            }
        }
        output
    }

    /// What changed in the graph since `against`, as one line per change under a heading that
    /// counts them, fenced: the text quotes the file.
    async fn diff(
        &self,
        ctx: &ToolContext,
        target: &Target,
    ) -> Result<(Value, GraphOutput), ToolError> {
        let kept = match &self.against {
            Against::Version(sha256) => Some(kept_version(ctx, sha256)?),
            Against::File(_) | Against::Revision(_) => None,
        };
        let (against, target_for_read) = (self.against.clone(), target.clone());
        let cancel = ctx.cancel.clone();
        let (old, new) = smol::unblock(move || {
            let new = read_graph(&target_for_read.path)?;
            let old = match &against {
                Against::Version(_) => kept,
                Against::File(_) => target_for_read
                    .other
                    .as_deref()
                    .map(read_graph)
                    .transpose()?,
                Against::Revision(revision) => at_revision(
                    &target_for_read.path,
                    revision,
                    target_for_read.repository.as_ref(),
                    &|| cancel.is_cancelled(),
                )?,
            };
            Ok::<_, ToolError>((old, new))
        })
        .await?;
        let new_document = graphs::parse(&new).map_err(graph_error)?;
        let old_document = old
            .as_deref()
            .map(graphs::parse)
            .transpose()
            .map_err(graph_error)?;
        let (summary, counts) = graph_diff::summary(old_document.as_ref(), Some(&new_document));
        let text = fenced(&summary);
        let value = json!({
            PATH_FIELD: target.shown,
            AGAINST_FIELD: self.against.shown(),
            "untrusted": true,
            "summary": text,
            "counts": Counts::Graph(counts.clone()),
        });
        let mut output = self.output(target, text);
        output.media = stored(ctx, &new);
        output.before_media = old.as_deref().and_then(|old| stored(ctx, old));
        output.size = Some(GraphSize::of(&new_document));
        output.changes = Some(counts);
        Ok((value, output))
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
                Ok((value, output)) => {
                    if let Some(hosted) = &ctx.hosted {
                        hosted.offer(value);
                    }
                    let written = self
                        .action
                        .writes()
                        .then(|| target.path.display().to_string());
                    ToolExecResult::from(Ok(ToolOutput::Graph(output))).with_written_path(written)
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

/// Who a write is recorded by: the session, else Caudra's agent.
fn writer(ctx: &ToolContext) -> String {
    ctx.session_id.as_ref().map_or_else(
        || UNSAVED_WRITER.to_owned(),
        |session| format!("{SESSION_WRITER}{}", session.id()),
    )
}

/// The file at `target` while it is the version `sha256`.
fn version(target: &Target, sha256: &str) -> Option<Vec<u8>> {
    read_graph(&target.path)
        .ok()
        .filter(|bytes| graphs::sha256(bytes) == sha256)
}

/// The items of the list `field`, each refused by its place in the list with `shape`.
fn listed<T: DeserializeOwned>(
    value: Option<&Value>,
    field: &str,
    shape: &str,
) -> Result<Vec<T>, ParseError> {
    let Some(Value::Array(items)) = value else {
        return Err(invalid(format!(
            "{field} is missing. Pass a list of {shape}"
        )));
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            serde_json::from_value(item.clone()).map_err(|error| {
                invalid(format!(
                    "{field}[{index}] cannot be read ({error}). Write it as {shape}"
                ))
            })
        })
        .collect()
}

/// `null` read as the field's default, as an absent field is.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn invalid(message: impl Into<String>) -> ParseError {
    ParseError::custom(message.into())
}

fn refused(message: impl Into<String>) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message.into())
}

fn text(input: &Value, field: &str, action: GraphAction) -> Result<String, ParseError> {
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

/// Refuses a path that names no `.cgraph` file.
pub(crate) fn require_cgraph(path: &Path) -> Result<(), ToolError> {
    match is_graph_file(path) {
        true => Ok(()),
        false => Err(refused(format!("{} {NOT_CGRAPH}", path.display()))),
    }
}

/// The file at `path`, refused past the size cap before it is read.
pub(crate) fn read_graph(path: &Path) -> Result<Vec<u8>, ToolError> {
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

/// Keeps `bytes` as a version this session's calls returned, so a later diff can compare with it.
fn keep(ctx: &ToolContext, bytes: &[u8]) -> Option<StoredMedia> {
    let media = stored(ctx, bytes)?;
    ctx.code.keep_graph_version(media.sha256.as_str());
    Some(media)
}

/// Puts `bytes` in the media store, where a card opens them.
fn stored(ctx: &ToolContext, bytes: &[u8]) -> Option<StoredMedia> {
    match store_for(ctx.tool_output_store.as_deref())?.put(bytes) {
        Ok(media) => Some(media),
        Err(error) => {
            warn!(%error, sha256 = graphs::sha256(bytes), "a graph version was not stored");
            None
        }
    }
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
        Answer::Resolved(resolution) => serde_json::to_value(resolution),
        Answer::Queue(pending) => {
            let mut value = serde_json::to_value(pending.page);
            if let Ok(Value::Object(fields)) = &mut value {
                fields.insert(COUNTS_FIELD.to_owned(), json!(pending.counts));
            }
            value
        }
        other => {
            return Err(ToolError::new(
                ToolFailure::Other,
                format!("the graph engine answered a read with {other:?}"),
            ));
        }
    };
    value.map_err(|error| ToolError::new(ToolFailure::Other, error.to_string()))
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
    use std::process::Command;

    use caudra_config::{Effect, Feature, FeatureFlags, PermissionRule, ToolKey};
    use caudra_storage::tool_outputs::ToolOutputStore;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::tool_dispatch::{self, Emit};
    use crate::code::gateway::{EMPTY_ARRAY_HINT, builtin_modules, called_directly};
    use crate::code::hosted::HostedCall;
    use crate::code::js::JsRunner;
    use crate::code::names::GRAPH_MODULE;
    use crate::code::output::{CodeCallStatus, CodeOutcome};
    use crate::code::runner::install;
    use crate::code::tool_module::GRAPH_DOC;
    use crate::code::types::Type;
    use crate::media_diff::GraphCounts;
    use crate::media_diff::tests::{BREAKOUT, BREAKOUT_INSTRUCTION, assert_fenced};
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
    const GIT_NAME: &str = "Caudra Test";
    const GIT_EMAIL: &str = "test@caudra.invalid";
    const NO_GIT_CONFIG: &str = "no-global-config";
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
  added: diff.counts.added,
  summary: diff.summary,
};"#;
    const TOKIO: &str = "o_tokio";
    /// Proposes an object, reads the queue, accepts the entry, and resolves its name.
    const REVIEW_FLOW: &str = r#"const g = await graph.create("deps.cgraph", { preset: "software" });
const proposed = await graph.propose(g, [{ kind: "object", id: "o_tokio", fields: { label: "tokio", types: ["t:software/Library"] } }], { reason: "Cargo.toml names it", screen: false });
const queue = await graph.queue(proposed);
const reviewed = await graph.review(proposed, [{ target: "o_tokio", verdict: "accept" }]);
const after = await graph.queue(reviewed);
const resolved = await graph.resolve(reviewed, "tokio");
return {
  proposed: proposed.written,
  waiting: queue.items.map((entry) => entry.target),
  reviewed: reviewed.written.length,
  left: after.total,
  resolved: resolved.id,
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

    fn card(done: &ToolDoneEvent) -> &GraphOutput {
        let ToolOutput::Graph(output) = &done.output else {
            panic!("a graph card, got {:?}", done.output);
        };
        output
    }

    fn answer(done: &ToolDoneEvent) -> Value {
        serde_json::from_str(&card(done).text).unwrap()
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
        assert_eq!(result["added"], json!(3));
        assert!(
            result["summary"].as_str().unwrap().contains(SERDE),
            "{result}"
        );
    }

    #[test]
    fn a_proposal_waits_in_the_queue_until_a_review_accepts_it() {
        let project = Project::new();
        let done = project.snippet(REVIEW_FLOW);
        let ToolOutput::Code(run) = &done.output else {
            panic!("a code card, got {:?}", done.output);
        };
        assert_eq!(run.outcome, CodeOutcome::Completed, "{run:?}");
        let result: Value = serde_json::from_str(run.result.as_deref().unwrap()).unwrap();
        assert_eq!(
            result,
            json!({
                "proposed": [TOKIO],
                "waiting": [TOKIO],
                "reviewed": 1,
                "left": 0,
                "resolved": TOKIO,
            })
        );
    }

    #[test]
    fn a_propose_card_counts_what_waits_for_review() {
        let project = Project::new();
        let created = answer(&project.dispatched(json!({"action": "create", "path": DEPS})));
        let records = json!([{"kind": "object", "id": TOKIO, "fields": {"label": "tokio"}}]);

        let proposed = project.dispatched(
            json!({"action": "propose", "graph": created, "records": records, "screen": false}),
        );
        let queued = project.dispatched(json!({"action": "queue", "graph": answer(&proposed)}));

        assert!(!proposed.is_error, "{:?}", proposed.output);
        assert_eq!(card(&proposed).annotation().as_deref(), Some("1 proposed"));
        assert_eq!(card(&queued).annotation().as_deref(), Some("1 waiting"));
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

    #[test_case(FeatureFlags::NONE, Some(EXPERIMENT_OFF) ; "off")]
    #[test_case(FeatureFlags::NONE.with(Feature::Graphs), None ; "on")]
    fn the_graph_module_is_unavailable_while_its_experiment_is_off(
        features: FeatureFlags,
        reason: Option<&str>,
    ) {
        let project = Project::under(Vec::new(), features);
        let modules = builtin_modules(&project.ctx);
        let graph = modules
            .iter()
            .find(|module| module.doc().namespace == GRAPH_MODULE)
            .unwrap();
        assert_eq!(graph.unavailable().as_deref(), reason);
    }

    #[test]
    fn a_call_is_refused_while_the_experiment_is_off() {
        let project = Project::under(Vec::new(), FeatureFlags::NONE);
        let done = project.snippet(&format!("return await graph.create({DEPS:?});"));
        let ToolOutput::Code(run) = &done.output else {
            panic!("a code card, got {:?}", done.output);
        };
        assert_ne!(run.outcome, CodeOutcome::Completed, "{run:?}");
        assert!(!project.root.join(DEPS).exists());
    }

    #[test]
    fn a_patch_card_counts_what_changed_since_the_version_it_started_from() {
        let project = Project::new();
        let created = project.dispatched(json!({"action": "create", "path": DEPS}));
        let ops = json!([{"op": "upsert", "id": SERDE, "fields": {"label": "serde"}}]);

        let done =
            project.dispatched(json!({"action": "patch", "graph": answer(&created), "ops": ops}));

        let patched = card(&done);
        let added = GraphCounts {
            added: 1,
            ..GraphCounts::default()
        };
        assert_eq!(patched.changes, Some(added));
        assert_eq!(patched.annotation().as_deref(), Some("1 added"));
        assert_eq!(patched.size.as_ref().map(|size| size.nodes), Some(1));
        let version =
            |media: &Option<StoredMedia>| media.as_ref().map(|media| media.sha256.to_string());
        assert_eq!(
            version(&patched.before_media),
            version(&card(&created).media)
        );
        assert_eq!(
            version(&patched.media),
            answer(&done)[SHA256_FIELD].as_str().map(str::to_owned)
        );
        assert_eq!(done.output.as_text(), patched.text);
    }

    #[test]
    fn a_diff_card_fences_what_it_quotes_from_the_file() {
        let project = Project::new();
        let created = answer(&project.dispatched(json!({"action": "create", "path": DEPS})));
        let ops = json!([{"op": "upsert", "id": SERDE, "fields": {"label": BREAKOUT}}]);
        let next =
            answer(&project.dispatched(json!({"action": "patch", "graph": created, "ops": ops})));

        let done = project.dispatched(json!({"action": "diff", "graph": next, "against": created}));

        let diffed = card(&done);
        assert_fenced(&diffed.text, &[BREAKOUT_INSTRUCTION]);
        assert_eq!(
            diffed.changes.as_ref().map(|changes| changes.added),
            Some(1)
        );
        assert!(diffed.before_media.is_some());
    }

    #[test]
    fn a_diff_against_a_revision_reads_the_committed_graph_through_the_git_engine() {
        crate::engine::run_in_process();
        let project = Project::new();
        let created = answer(&project.dispatched(json!({"action": "create", "path": DEPS})));
        for args in [
            &["init", "-q"][..],
            &["add", DEPS],
            &["commit", "-q", "-m", "first"],
        ] {
            let status = Command::new("git")
                .args(args)
                .current_dir(&project.root)
                .env("GIT_CONFIG_GLOBAL", project.root.join(NO_GIT_CONFIG))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", GIT_NAME)
                .env("GIT_AUTHOR_EMAIL", GIT_EMAIL)
                .env("GIT_COMMITTER_NAME", GIT_NAME)
                .env("GIT_COMMITTER_EMAIL", GIT_EMAIL)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let ops = json!([{"op": "upsert", "id": SERDE, "fields": {"label": "serde"}}]);
        project.dispatched(json!({"action": "patch", "graph": created, "ops": ops}));

        let call = GraphTool
            .parse(&json!({"action": "diff", "graph": DEPS}))
            .unwrap();
        let output = smol::block_on(call.execute(&project.ctx)).output.unwrap();

        let ToolOutput::Graph(diffed) = output else {
            panic!("a graph card, got {output:?}");
        };
        assert_eq!(
            diffed.changes.as_ref().map(|changes| changes.added),
            Some(1)
        );
        assert!(diffed.before_media.is_some());
    }

    #[test]
    fn a_check_lists_the_first_problems_on_its_card() {
        let project = Project::new();
        let dangling = "{\"cgraph\":0}\n{\"kind\":\"link\",\"id\":\"l_1\",\"from\":\"o_x\",\"to\":\"o_y\",\"type\":\"lt:x/y\"}\n";
        fs::write(project.root.join(DEPS), dangling).unwrap();

        let done = project.dispatched(json!({"action": "validate", "graph": DEPS}));

        let checked = card(&done);
        let total = answer(&done)["total"].as_u64().unwrap() as usize;
        assert!(total > 0, "{:?}", checked);
        assert_eq!(checked.problem_count(), total);
        assert_eq!(
            checked.annotation(),
            Some(crate::types::counted(total, "problem"))
        );
    }

    #[test_case(json!({"view": null}) ; "a_view")]
    #[test_case(json!({"descending": null, "where": null}) ; "a_flag_and_a_map")]
    fn a_null_field_reads_as_left_out(fields: Value) {
        let project = Project::new();
        project.dispatched(json!({"action": "create", "path": DEPS}));
        let mut input = json!({"action": "find", "graph": DEPS});
        input
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());

        let done = project.dispatched(input);

        assert!(!done.is_error, "{:?}", done.output);
        assert_eq!(answer(&done)["total"], json!(0));
    }

    /// The fields of `value` that `ty` requires and `value` lacks, each by its path from `at`.
    fn missing(ty: &Type, value: &Value, at: &str) -> Vec<String> {
        match (ty, value) {
            (Type::Named(named), _) => missing(&named.ty, value, at),
            (Type::Nullable(_), Value::Null) => Vec::new(),
            (Type::Nullable(inner), _) => missing(inner, value, at),
            (Type::List(item), Value::Array(items)) => items
                .iter()
                .enumerate()
                .flat_map(|(index, value)| missing(item, value, &format!("{at}[{index}]")))
                .collect(),
            (Type::Object(fields) | Type::Open(fields), Value::Object(object)) => fields
                .iter()
                .filter(|field| !field.in_options())
                .flat_map(|field| {
                    let at = format!("{at}.{}", field.name);
                    match object.get(field.name) {
                        Some(value) => missing(&field.ty, value, &at),
                        None => vec![at],
                    }
                })
                .collect(),
            (Type::Union(types), _) => types
                .iter()
                .map(|ty| missing(ty, value, at))
                .min_by_key(Vec::len)
                .unwrap_or_default(),
            (Type::List(_) | Type::Object(_) | Type::Open(_), _) => vec![at.to_owned()],
            _ => Vec::new(),
        }
    }

    /// A claim backed by a quote, a quoted link and a note, so every kind of answer has items.
    fn backed(project: &Project) -> Value {
        let created = answer(
            &project.dispatched(json!({"action": "create", "path": DEPS, "preset": "software"})),
        );
        let ops = json!([
            {"op": "upsert", "id": "o_app", "fields": {"label": "app"}},
            {"op": "upsert", "id": SERDE, "fields": {"label": "serde"}},
            {"op": "upsert", "id": "s_docs", "fields": {"title": "Docs", "url": "https://example.com"}},
            {"op": "upsert", "id": "l_app_serde", "fields": {"from": "o_app", "to": SERDE, "type": "lt:software/depends_on", "evidence": [{"source": "s_docs", "selector": {"exact": "app uses serde"}}]}},
            {"op": "upsert", "id": "c_version", "fields": {"subject": SERDE, "predicate": "p:software/version", "value": "1.0", "source": "s_docs", "selector": {"exact": "serde 1.0"}}},
            {"op": "upsert", "id": "n_app", "fields": {"author": "user", "body": "Checked.", "targets": ["o_app"]}},
        ]);
        let done = project.dispatched(json!({"action": "patch", "graph": created, "ops": ops}));
        assert!(!done.is_error, "{:?}", done.output);
        answer(&done)
    }

    #[test_case("open", json!({}))]
    #[test_case("schema", json!({}))]
    #[test_case("get", json!({"ids": [SERDE, "o_gone"]}))]
    #[test_case("find", json!({}))]
    #[test_case("neighbors", json!({"ids": ["o_app"]}))]
    #[test_case("paths", json!({"from": "o_app", "to": SERDE}))]
    #[test_case("evidence", json!({"ids": [SERDE, "l_app_serde", "o_app"]}))]
    #[test_case("claims", json!({}))]
    #[test_case("facts", json!({"id": SERDE}))]
    #[test_case("query", json!({"gql": "MATCH (a) RETURN a.label LIMIT 5"}))]
    #[test_case("validate", json!({}))]
    #[test_case("patch", json!({"ops": [{"op": "upsert", "id": "o_new", "fields": {"label": "new"}}]}))]
    #[test_case("resolve", json!({"label": "serde"}))]
    #[test_case("queue", json!({}))]
    #[test_case("propose", json!({"records": [{"kind": "object", "id": "o_new", "fields": {"label": "new"}}]}))]
    #[test_case("review", json!({"decisions": [{"target": "o_app", "verdict": "dispute"}]}))]
    fn every_answer_holds_every_field_its_declaration_requires(action: &str, fields: Value) {
        let project = Project::new();
        let graph = backed(&project);
        let mut input = json!({"action": action, "graph": graph});
        input
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let done = project.dispatched(input);
        assert!(!done.is_error, "{:?}", done.output);
        let declared = &GRAPH_DOC.member(action).unwrap().returns;
        assert_eq!(
            missing(declared, &answer(&done), action),
            Vec::<String>::new()
        );
    }

    #[test_case("return await mcp.graph.find(\"deps.cgraph\");", &called_directly(GRAPH_MODULE) ; "a_module_reached_through_mcp")]
    #[test_case("const ops = [];\nops.push({ op: \"remove\", id: \"o_a\" });\nreturn await graph.patch(\"deps.cgraph\", ops);", EMPTY_ARRAY_HINT ; "an_untyped_empty_array")]
    fn a_rejected_snippet_says_how_to_fix_a_common_mistake(snippet: &str, hint: &str) {
        let done = Project::new().snippet(snippet);
        let ToolOutput::Code(run) = &done.output else {
            panic!("a code card, got {:?}", done.output);
        };
        let CodeOutcome::Rejected { message } = &run.outcome else {
            panic!("a rejected run, got {run:?}");
        };
        assert!(message.contains(hint), "{message}");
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
