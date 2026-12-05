//! `drawing`: Excalidraw `.excalidraw` drawings a `code` snippet creates, reads and edits through
//! the `drawing` module.
//!
//! A call settles the drawing's canonical file once and uses it for everything. A read asks as a
//! file read would, and an edit as a file write would. An edit changes the drawing it loaded and
//! saves it atomically only while the file still holds what the call loaded, so a change made
//! meanwhile is never overwritten. Every version a call reads or leaves goes into the media store,
//! and the agent's turn starts with what changed since in each drawing it saw.

use std::borrow::Cow;
use std::fmt::Display;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use caudra_browser::render::Theme;
use caudra_files::fs::read::{SaveError, replace_snapshot};
use caudra_storage::media::{MediaHash, MediaStore, StoredMedia};
use caudra_storage::paths::incremental_canonicalize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tempfile::NamedTempFile;

use crate::agent::tool_dispatch::unasked_read_target;
use crate::code::drawing::diff::diff;
use crate::code::drawing::output::tally;
use crate::code::drawing::{
    Camera, Change, Deck, Description, DrawingAction, DrawingError, DrawingOutput, Filter,
    MAX_FILE_BYTES, Scene, Unbound, create, read_drawing, require_excalidraw, within_bound,
};
use crate::code::editors;
use crate::code::versions::SeenVersions;
use crate::media_diff::MediaKind;
use crate::permissions::{
    PermissionAuthorityProfile, PermissionResourceAccess, PermissionResourceKind, PermissionRisk,
    filesystem_permission_resource,
};
use crate::tools::native::drawing_export::{
    DeckCall, EXPORT_ACTION, FORMAT_FIELD, FORMATS, NOTES_FIELD, RENDER_ACTION, SLIDES_FIELD,
    STEP_FIELD, STEPS_FIELD, THEME_FIELD, TO_FIELD,
};
use crate::tools::native::media_diff_call::{self, DiffCall};
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, PlanModeAccess, Tool, ToolEffect, ToolError, ToolExecResult, ToolFailure,
    ToolInvocation,
};
use crate::tools::{DescriptionContext, ToolAudience, ToolContext, relative_path, resolve_path};
use crate::types::ToolOutput;

pub const NAME: &str = "drawing";
pub const DESCRIPTION: &str = "Creates, reads and edits Excalidraw .excalidraw drawings for the `drawing` module of the `code` tool.";
pub const UNAVAILABLE: &str = "drawing is unavailable: it works on this machine's files, and this session's tools run on another host, or the profile or `disabled_tools` turns off the `files` tool group";
#[cfg(unix)]
const NEW_FILE_MODE: u32 = 0o600;
const ACTION_FIELD: &str = "action";
const PATH_FIELD: &str = "path";
const ELEMENTS_FIELD: &str = "elements";
const APP_STATE_FIELD: &str = "appState";
const IDS_FIELD: &str = "ids";
const TYPES_FIELD: &str = "types";
const ID_FIELD: &str = "id";
const PROPS_FIELD: &str = "props";
const NO_STATE: &str = "the state directory is unavailable, so drawing cannot keep versions";
const IGNORED_BECAUSE: &str =
    "a bound end meets its shape where the arrow points, as with start and end";
const DID_NOT_BIND: &str = "Did not bind";
const UNBOUND_BECAUSE: &str = "the arrow's line misses the shape or stops short of it. Delete the arrow and add it again with that end at the shape";
/// The binding fields or arrow ends a note line names before it counts the rest.
const MAX_NOTED: usize = 5;
const REMINDER_OPEN: &str = "<system-reminder>\n";
const REMINDER_CLOSE: &str = "\n</system-reminder>";
pub(crate) const CHANGED_HEADING: &str = "# Drawing changed: ";
const CHANGED_SINCE: &str = " (since your last drawing call)";
const UNREADABLE: &str = "It can no longer be read: ";
const UNCOMPARABLE: &str =
    "The version you last saw can no longer be compared with it. Read it again with drawing.read.";
const READ_ONLY_NOW: &str = "It is read-only now: ";
const MORE_CHANGED: &str = "more drawings changed (since your last drawing call)";
const MORE_LATER: &str =
    "Read them with drawing.read, or a later turn reports what changed in each.";
const ELEMENT_NOUN: &str = "element";
const SLIDE_NOUN: &str = "slide";
const ISSUE_NOUN: &str = "issue";
/// The most changed drawings one turn's start reports in full.
const MAX_REPORTED: usize = 3;
/// The drawings past [`MAX_REPORTED`] a turn's start names before it counts the rest.
const MAX_NAMED_MORE: usize = 10;

pub struct DrawingTool;

impl Tool for DrawingTool {
    fn name(&self) -> &str {
        NAME
    }

    fn description(&self, _ctx: &DescriptionContext) -> Cow<'_, str> {
        Cow::Borrowed(DESCRIPTION)
    }

    fn schema(&self) -> Value {
        let actions: Vec<&str> = DrawingAction::ALL
            .iter()
            .map(|action| action.name())
            .chain([media_diff_call::ACTION, RENDER_ACTION, EXPORT_ACTION])
            .collect();
        json!({"type": "object", "properties": {
            ACTION_FIELD: {"type": "string", "enum": actions},
            PATH_FIELD: {"type": "string", "description": "The .excalidraw file"},
            ELEMENTS_FIELD: {"type": "array", "items": {"type": "object"}, "description": "For create and add: element skeletons"},
            APP_STATE_FIELD: {"type": "object", "description": "For create: view settings"},
            IDS_FIELD: {"type": "array", "items": {"type": "string"}, "description": "For read: the elements to list. For delete: the elements to delete"},
            TYPES_FIELD: {"type": "array", "items": {"type": "string"}, "description": "For read: the element types to list"},
            ID_FIELD: {"type": "string", "description": "For update: the element"},
            PROPS_FIELD: {"type": "object", "description": "For update: the fields to change"},
            media_diff_call::AGAINST_FIELD: {"description": "For diff: another .excalidraw file, a branch, tag or commit id, or a version an earlier call returned"},
            SLIDES_FIELD: {"type": "array", "items": {"type": "integer"}, "description": "For render and export: the slides by their number in Present"},
            STEP_FIELD: {"type": "integer", "description": "For render: the step each slide shows"},
            STEPS_FIELD: {"type": "boolean", "description": "For export: a page per step"},
            NOTES_FIELD: {"type": "boolean", "description": "For export: a handout with each slide's notes"},
            THEME_FIELD: {"type": "string", "enum": [Theme::Light.name(), Theme::Dark.name()], "description": "For render and export: the theme"},
            TO_FIELD: {"type": "string", "description": "For export: the .pdf or .png file, or a folder for PNGs"},
            FORMAT_FIELD: {"type": "string", "enum": FORMATS, "description": "For export: pdf or png, else what `to` names"},
        }, "required": [ACTION_FIELD, PATH_FIELD], "additionalProperties": false})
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
        match input.get(ACTION_FIELD).and_then(Value::as_str) {
            Some(media_diff_call::ACTION) => {
                let path = required(input, PATH_FIELD)?;
                DiffCall::parse(MediaKind::Drawing, path, input)
                    .map(|call| Box::new(call) as Box<dyn ToolInvocation>)
            }
            Some(action @ (RENDER_ACTION | EXPORT_ACTION)) => {
                DeckCall::parse(input, action).map(|call| Box::new(call) as Box<dyn ToolInvocation>)
            }
            _ => DrawingCall::parse(input).map(|call| Box::new(call) as Box<dyn ToolInvocation>),
        }
    }
}

pub fn available(ctx: &ToolContext) -> bool {
    ctx.workspace_session.is_none()
}

enum Request {
    Create {
        elements: Vec<Value>,
        app_state: Option<Map<String, Value>>,
    },
    Read(Filter),
    Slides,
    Edit(Edit),
}

/// A change to a drawing that exists.
enum Edit {
    Add(Vec<Value>),
    Update {
        id: String,
        props: Map<String, Value>,
    },
    Delete(Vec<String>),
}

impl Edit {
    fn apply(&self, scene: &mut Scene) -> Result<Change, DrawingError> {
        match self {
            Self::Add(elements) => scene.add(elements),
            Self::Update { id, props } => scene.update(id, props),
            Self::Delete(ids) => scene.delete(ids),
        }
    }
}

struct DrawingCall {
    action: DrawingAction,
    request: Request,
    raw_path: String,
    path: OnceLock<PathBuf>,
}

fn invalid(message: impl Into<String>) -> ParseError {
    ParseError::custom(message.into())
}

/// The input's `name` field, or `None` when it is absent or null.
pub(super) fn field<T: DeserializeOwned>(
    input: &Value,
    name: &str,
) -> Result<Option<T>, ParseError> {
    match input.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => T::deserialize(value)
            .map(Some)
            .map_err(|error| invalid(format!("{name}: {error}"))),
    }
}

pub(super) fn required<T: DeserializeOwned>(input: &Value, name: &str) -> Result<T, ParseError> {
    field(input, name)?.ok_or_else(|| invalid(format!("{name} is required")))
}

impl DrawingCall {
    fn parse(input: &Value) -> Result<Self, ParseError> {
        let action = input
            .get(ACTION_FIELD)
            .and_then(Value::as_str)
            .and_then(DrawingAction::parse)
            .ok_or_else(|| invalid("action must name a drawing call"))?;
        let request = match action {
            DrawingAction::Create => Request::Create {
                elements: field(input, ELEMENTS_FIELD)?.unwrap_or_default(),
                app_state: field(input, APP_STATE_FIELD)?,
            },
            DrawingAction::Read => Request::Read(Filter {
                ids: field(input, IDS_FIELD)?.unwrap_or_default(),
                types: field(input, TYPES_FIELD)?.unwrap_or_default(),
            }),
            DrawingAction::Add => Request::Edit(Edit::Add(required(input, ELEMENTS_FIELD)?)),
            DrawingAction::Update => Request::Edit(Edit::Update {
                id: required(input, ID_FIELD)?,
                props: required(input, PROPS_FIELD)?,
            }),
            DrawingAction::Delete => Request::Edit(Edit::Delete(required(input, IDS_FIELD)?)),
            DrawingAction::Slides => Request::Slides,
        };
        Ok(Self {
            action,
            request,
            raw_path: required(input, PATH_FIELD)?,
            path: OnceLock::new(),
        })
    }

    /// The drawing's canonical path, settled off the executor the first time it is asked for.
    async fn path(&self, ctx: &ToolContext) -> Result<&Path, ToolError> {
        if let Some(path) = self.path.get() {
            return Ok(path);
        }
        let (raw, cwd, action) = (
            self.raw_path.clone(),
            ctx.permissions.project_cwd(),
            self.action,
        );
        let path = smol::unblock(move || locate(&raw, &cwd, action))
            .await
            .map_err(tool_error)?;
        Ok(self.path.get_or_init(|| path))
    }

    /// The file the call writes, or with `writes` unset, the file it only reads, once settled.
    fn targets(&self, writes: bool) -> Vec<PathBuf> {
        self.path
            .get()
            .filter(|_| self.action.writes() == writes)
            .cloned()
            .into_iter()
            .collect()
    }
}

pub(super) fn tool_error(error: DrawingError) -> ToolError {
    let failure = match error {
        DrawingError::Missing(_) => ToolFailure::NotFound,
        DrawingError::Io(_) => ToolFailure::Other,
        _ => ToolFailure::InvalidInput,
    };
    ToolError::new(failure, error.to_string())
}

/// The canonical path of the drawing a call naming `raw` from `cwd` works on, every link and `..`
/// resolved, which permissions, versions, reads and writes all use: an existing file's own path,
/// or for a drawing `create` makes, its folder's with the name appended.
pub(super) fn locate(
    raw: &str,
    cwd: &Path,
    action: DrawingAction,
) -> Result<PathBuf, DrawingError> {
    let named = resolve_path(raw, cwd).map_err(DrawingError::Path)?;
    let path = incremental_canonicalize(Path::new(&named))
        .ok_or_else(|| DrawingError::Path(format!("{named} cannot be resolved")))?;
    require_excalidraw(&path)?;
    let shown = path.display().to_string();
    match (action, path.exists()) {
        (DrawingAction::Create, true) => Err(DrawingError::Exists(shown)),
        (DrawingAction::Create, false) | (_, true) => Ok(path),
        (_, false) => Err(DrawingError::Missing(shown)),
    }
}

impl ToolInvocation for DrawingCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(format!(
            "{} {}",
            self.action.name(),
            relative_path(&self.raw_path, root)
        )))
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.targets(true)
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.targets(false)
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
        Box::pin(std::future::ready(self.path.get().map(|path| {
            PermissionScopes::single(path.display().to_string())
        })))
    }

    /// A read asks to read the file. An edit asks as a file write does, through the scopes, so
    /// the rules that hold a file tool's writes hold it too.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if !available(ctx) {
                return Err(ToolError::new(ToolFailure::Other, UNAVAILABLE));
            }
            let path = self.path(ctx).await?;
            if self.action.writes() {
                return Ok(None);
            }
            let resource = filesystem_permission_resource(
                PermissionResourceKind::File,
                path,
                PermissionResourceAccess::Read,
                &ctx.permissions.project_cwd(),
            );
            Ok(Some(
                PermissionIntent::new(
                    PermissionScopes::single(path.display().to_string()),
                    vec![resource],
                    PermissionRisk::Low,
                )
                .with_authority(PermissionAuthorityProfile::Filesystem {
                    input_pointers: Vec::new(),
                }),
            ))
        })
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let path = match self.path(ctx).await {
                Ok(path) => path.to_path_buf(),
                Err(error) => return ToolExecResult::failed(error.failure, error.message),
            };
            let Some(store) = crate::media::store_for(ctx.tool_output_store.as_deref()) else {
                return ToolExecResult::failed(ToolFailure::Other, NO_STATE);
            };
            editors::saved_before(ctx, &self.raw_path, path.clone(), None).await;
            let session = Session {
                store,
                versions: ctx.code.drawings().clone(),
                cwd: ctx.permissions.project_cwd(),
            };
            let writes = self.action.writes();
            let hosted = ctx.hosted.clone();
            match smol::unblock(move || session.run(&self, &path)).await {
                Ok((output, value)) => {
                    if let Some(hosted) = hosted {
                        hosted.offer(value);
                    }
                    let written = writes.then(|| output.path.clone());
                    ToolExecResult::from(Ok(ToolOutput::Drawing(output))).with_written_path(written)
                }
                Err(error) => {
                    let error = tool_error(error);
                    ToolExecResult::failed(error.failure, error.message)
                }
            }
        })
    }
}

/// What a snippet receives from an edit: the drawing's version and the ids the edit touched.
#[derive(Serialize)]
struct Edited<'a> {
    path: String,
    version: String,
    added: &'a [String],
    updated: &'a [String],
    removed: &'a [String],
    more: usize,
    camera: Option<&'a Camera>,
    ignored: &'a [String],
    unbound: &'a [Unbound],
    note: &'a str,
}

/// What a snippet receives from a read: the drawing's version and its description.
#[derive(Serialize)]
struct Described<'a> {
    path: String,
    version: String,
    #[serde(flatten)]
    drawing: &'a Description,
}

/// What a snippet receives from `slides`: the drawing's version and its deck.
#[derive(Serialize)]
struct Presented<'a> {
    path: String,
    version: String,
    #[serde(flatten)]
    deck: &'a Deck,
}

/// What a call works with besides its own input.
struct Session {
    store: MediaStore,
    versions: SeenVersions,
    cwd: PathBuf,
}

impl Session {
    fn shown(&self, path: &Path) -> String {
        relative_path(&path.to_string_lossy(), &self.cwd)
    }

    /// Stores `bytes` as the version of the drawing at `path` the agent saw last.
    fn keep(&self, path: &Path, bytes: &[u8]) -> Result<StoredMedia, DrawingError> {
        let media = self.put(bytes)?;
        self.versions.see(path, media.sha256.clone());
        Ok(media)
    }

    fn put(&self, bytes: &[u8]) -> Result<StoredMedia, DrawingError> {
        self.store
            .put(bytes)
            .map_err(|error| DrawingError::Io(error.to_string()))
    }

    fn stored(&self, version: &MediaHash) -> Option<Vec<u8>> {
        fs::read(self.store.path(version))
            .ok()
            .filter(|bytes| MediaHash::of(bytes) == *version)
    }

    fn run(&self, call: &DrawingCall, path: &Path) -> Result<(DrawingOutput, Value), DrawingError> {
        let edit = match &call.request {
            Request::Create {
                elements,
                app_state,
            } => {
                let (scene, change) = create(elements, app_state.as_ref())?;
                let bytes = scene.to_json().into_bytes();
                let created = self.put(&bytes)?;
                write_new(path, &bytes)?;
                self.versions.see(path, created.sha256.clone());
                return Ok(self.edited(call.action, path, created, &change));
            }
            Request::Read(filter) => {
                let current = read_drawing(path)?;
                let description = Scene::load(&current)?.describe(filter);
                return Ok(self.read(path, self.keep(path, &current)?, &description));
            }
            Request::Slides => {
                let current = read_drawing(path)?;
                let deck = Scene::load(&current)?.slides()?;
                return Ok(self.slides(path, self.keep(path, &current)?, &deck));
            }
            Request::Edit(edit) => edit,
        };
        let current = read_drawing(path)?;
        let mut scene = Scene::load(&current)?;
        let change = edit.apply(&mut scene)?;
        if change.left_unchanged() {
            return Ok(self.edited(call.action, path, self.keep(path, &current)?, &change));
        }
        let before = self.put(&current)?;
        let bytes = scene.to_json().into_bytes();
        let after = self.put(&bytes)?;
        replace(path, &bytes, &current)?;
        self.versions.see(path, after.sha256.clone());
        let (mut output, value) = self.edited(call.action, path, after, &change);
        output.before_media = Some(before);
        Ok((output, value))
    }

    /// The reminders for the drawings in `seen`, each `(seen as, file, version seen)`, whose files
    /// changed since: the first few in full, then one naming the rest, which keep the version
    /// seen until a turn reports them in full.
    fn reminders(&self, seen: Vec<(PathBuf, PathBuf, MediaHash)>) -> Vec<String> {
        let mut reminders = Vec::new();
        let mut more = Vec::new();
        for (seen_as, path, version) in seen {
            if reminders.len() < MAX_REPORTED {
                reminders.extend(self.changed(&seen_as, &path, &version));
            } else if !read_drawing(&path).is_ok_and(|current| MediaHash::of(&current) == version) {
                more.push(self.shown(&path));
            }
        }
        if !more.is_empty() {
            reminders.push(more_changed(&more));
        }
        reminders
    }

    /// The reminder for the drawing at `path` when its file no longer holds `seen`, the version
    /// kept under `seen_as`, which then keeps the file's version instead. A file that can no
    /// longer be read gets a line saying so and is compared no more.
    fn changed(&self, seen_as: &Path, path: &Path, seen: &MediaHash) -> Option<String> {
        let shown = self.shown(path);
        let heading = format!("{CHANGED_HEADING}{shown}{CHANGED_SINCE}");
        let noted = |note: &str| Some(format!("{REMINDER_OPEN}{heading}\n{note}{REMINDER_CLOSE}"));
        let current = match read_drawing(path) {
            Ok(current) if MediaHash::of(&current) == *seen => return None,
            Ok(current) => current,
            Err(error) => {
                self.versions.forget(seen_as);
                return noted(&format!("{UNREADABLE}{error}."));
            }
        };
        self.keep(seen_as, &current).ok()?;
        let after = match Scene::load(&current) {
            Ok(after) => after,
            Err(error) => return noted(&format!("{UNREADABLE}{error}.")),
        };
        let Some(before) = self.stored(seen).and_then(|base| Scene::load(&base).ok()) else {
            return noted(UNCOMPARABLE);
        };
        let changes = diff(&before, &after);
        let read_only = after.read_only().filter(|_| before.read_only().is_none());
        let mut body = match changes.is_empty() {
            true => heading.clone(),
            false => changes.render(&heading, &shown),
        };
        match read_only {
            Some(reason) => body.push_str(&format!("\n{READ_ONLY_NOW}{reason}.")),
            None if changes.is_empty() => return None,
            None => {}
        }
        Some(format!("{REMINDER_OPEN}{body}{REMINDER_CLOSE}"))
    }

    fn read(
        &self,
        path: &Path,
        media: StoredMedia,
        description: &Description,
    ) -> (DrawingOutput, Value) {
        let shown = self.shown(path);
        let mut text = format!("Read {shown}: {}.", elements(description.count));
        if let Some(reason) = &description.read_only {
            text.push_str(&format!(" It is read-only: {reason}."));
        }
        let value = json!(Described {
            path: shown,
            version: media.sha256.to_string(),
            drawing: description,
        });
        let output = DrawingOutput::of(
            DrawingAction::Read,
            path.display().to_string(),
            media,
            &Change::default(),
            text,
        );
        (output, value)
    }

    fn slides(&self, path: &Path, media: StoredMedia, deck: &Deck) -> (DrawingOutput, Value) {
        let shown = self.shown(path);
        let issues = deck.issues.len()
            + deck
                .slides
                .iter()
                .map(|slide| slide.issues.len())
                .sum::<usize>();
        let text = format!(
            "Read the slides of {shown}: {}, {}.",
            counted(deck.count, SLIDE_NOUN),
            counted(issues, ISSUE_NOUN)
        );
        let value = json!(Presented {
            path: shown,
            version: media.sha256.to_string(),
            deck,
        });
        let output = DrawingOutput::of(
            DrawingAction::Slides,
            path.display().to_string(),
            media,
            &Change::default(),
            text,
        );
        (output, value)
    }

    fn edited(
        &self,
        action: DrawingAction,
        path: &Path,
        media: StoredMedia,
        change: &Change,
    ) -> (DrawingOutput, Value) {
        let shown = self.shown(path);
        let output = DrawingOutput::of(
            action,
            path.display().to_string(),
            media,
            change,
            report(action, &shown, change),
        );
        let value = json!(Edited {
            path: shown,
            version: output.media.sha256.to_string(),
            added: &output.added,
            updated: &output.updated,
            removed: &output.removed,
            more: output.more,
            camera: output.camera.as_ref(),
            ignored: &change.ignored,
            unbound: &change.unbound,
            note: &output.text,
        });
        (output, value)
    }
}

/// The reminder for the changed drawings past the ones a turn's start reports in full, `shown`
/// as the model names them.
fn more_changed(shown: &[String]) -> String {
    let mut named: Vec<String> = shown
        .iter()
        .take(MAX_NAMED_MORE)
        .map(|path| Value::from(path.as_str()).to_string())
        .collect();
    if shown.len() > MAX_NAMED_MORE {
        named.push(format!("and {} more", shown.len() - MAX_NAMED_MORE));
    }
    format!(
        "{REMINDER_OPEN}# {} {MORE_CHANGED}\n{}\n{MORE_LATER}{REMINDER_CLOSE}",
        shown.len(),
        named.join(", ")
    )
}

/// What changed in each drawing this agent has seen whose file changed since, for the reminders
/// a turn starts with. A drawing counts only while the rules let this agent read it without
/// asking anyone, judged as a `drawing.read` of it would be; any other is skipped and keeps the
/// version last seen. A reported file's version then counts as seen, so the next turn does not
/// report the change again.
pub async fn changed_since_seen(ctx: &ToolContext, store: MediaStore) -> Vec<String> {
    let versions = ctx.code.drawings().clone();
    let mut readable = Vec::new();
    for (seen_as, seen) in versions.all() {
        let read = json!({
            ACTION_FIELD: DrawingAction::Read.name(),
            PATH_FIELD: seen_as.to_string_lossy(),
        });
        if let Some(path) = unasked_read_target(ctx, NAME, &read).await {
            readable.push((seen_as, path, seen));
        }
    }
    if readable.is_empty() {
        return Vec::new();
    }
    let session = Session {
        store,
        versions,
        cwd: ctx.permissions.project_cwd(),
    };
    smol::unblock(move || session.reminders(readable)).await
}

/// What an edit of the drawing shown as `shown` did, in words.
fn report(action: DrawingAction, shown: &str, change: &Change) -> String {
    let touched = tally(
        change.added.len(),
        change.updated.len(),
        change.removed.len(),
    );
    let mut note = match action {
        DrawingAction::Create => format!("Created {shown} with {}.", elements(change.added.len())),
        _ if touched.is_empty() => format!("Left {shown} as it was."),
        _ => format!("Changed {shown}: {}.", touched.join(", ")),
    };
    if !change.ignored.is_empty() {
        note.push_str(&format!(
            "\nIgnored {}: {IGNORED_BECAUSE}.",
            named(&change.ignored)
        ));
    }
    if !change.unbound.is_empty() {
        note.push_str(&format!(
            "\n{DID_NOT_BIND} {}: {UNBOUND_BECAUSE}.",
            named(&change.unbound)
        ));
    }
    note
}

/// The first [`MAX_NOTED`] of `items`, then how many more there are.
fn named(items: &[impl Display]) -> String {
    let mut named = items
        .iter()
        .take(MAX_NOTED)
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    if items.len() > MAX_NOTED {
        named.push_str(&format!(" and {} more", items.len() - MAX_NOTED));
    }
    named
}

fn elements(count: usize) -> String {
    counted(count, ELEMENT_NOUN)
}

fn counted(count: usize, noun: &str) -> String {
    match count {
        1 => format!("1 {noun}"),
        count => format!("{count} {noun}s"),
    }
}

/// Writes `bytes` over the drawing at `path` while the file still holds `current`, the bytes the
/// call loaded, checked again right before the atomic rename.
fn replace(path: &Path, bytes: &[u8], current: &[u8]) -> Result<(), DrawingError> {
    within_bound(bytes.len() as u64)?;
    replace_snapshot(path, bytes, current, MAX_FILE_BYTES, None, || false)
        .map(|_| ())
        .map_err(|error| match error {
            SaveError::Stale(_) => DrawingError::Stale,
            error => DrawingError::Io(error.to_string()),
        })
}

/// Writes a drawing that must not exist yet, atomically and open to its owner only, as the file
/// tools write a new file.
fn write_new(path: &Path, bytes: &[u8]) -> Result<(), DrawingError> {
    within_bound(bytes.len() as u64)?;
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_data()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(NEW_FILE_MODE))?;
    }
    temp.persist_noclobber(path)
        .map_err(|error| match error.error.kind() {
            std::io::ErrorKind::AlreadyExists => DrawingError::Exists(path.display().to_string()),
            _ => DrawingError::Io(error.error.to_string()),
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use caudra_config::{Effect, FeatureFlags, PermissionRule, ToolKey};
    use std::future;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::sync::{Arc, Mutex};

    use caudra_storage::StateDir;
    use caudra_storage::id::SessionRef;
    use caudra_storage::tool_outputs::ToolOutputStore;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::code::editors::{EditorHost, SaveRequest};
    use crate::tools::test_support::stub_ctx_in;

    const FLOW: &str = "flow.excalidraw";
    const LINK: &str = "link.excalidraw";
    const STATE: &str = "state";
    const NEWER_FORMAT: &str = r#"{"type": "excalidraw", "version": 3, "source": "elsewhere", "elements": [], "appState": {}, "files": {}}"#;
    const NEWER_FORMAT_REASON: &str = "format version 3";
    const NOT_JSON: &str = "{ not json";
    const START: &str = "Start";
    const BEGIN: &str = "Begin";
    #[cfg(unix)]
    const MOVED: &str = "moved.excalidraw";
    #[cfg(unix)]
    const MKFIFO: &str = "mkfifo";
    #[cfg(unix)]
    const SHARED_MODE: u32 = 0o640;
    #[cfg(unix)]
    const PERMISSION_BITS: u32 = 0o777;

    struct Project {
        _dir: TempDir,
        ctx: ToolContext,
        session: Session,
    }

    impl Project {
        fn new() -> Self {
            Self::under(Vec::new())
        }

        /// A project whose agent works under the configured `rules`, with what a session gives
        /// the `drawing` tool: its registry, its versions and a state directory.
        fn under(rules: Vec<PermissionRule>) -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let state = StateDir::from_path(root.join(STATE));
            let ctx = stub_ctx_in(&root, rules);
            crate::tools::native::register(&ctx.registry, FeatureFlags::all()).unwrap();
            let session = Session {
                store: MediaStore::new(&state),
                versions: ctx.code.drawings().clone(),
                cwd: root,
            };
            Self {
                _dir: dir,
                ctx,
                session,
            }
        }

        fn changed(&self) -> Vec<String> {
            smol::block_on(changed_since_seen(&self.ctx, self.session.store.clone()))
        }

        fn path(&self, name: &str) -> PathBuf {
            self.session.cwd.join(name)
        }

        /// Saves the drawing `name` with box `a` labeled anew, as the user's editor would.
        fn relabel_elsewhere(&self, name: &str) {
            relabel(&self.path(name));
        }

        fn call(&self, input: Value) -> Result<(DrawingOutput, Value), DrawingError> {
            let call = DrawingCall::parse(&input).unwrap();
            let path = locate(&call.raw_path, &self.session.cwd, call.action)?;
            self.session.run(&call, &path)
        }

        /// Creates the drawing `name` with a labeled box `a` and an ellipse `b` beside it.
        fn create(&self, name: &str) -> (DrawingOutput, Value) {
            let boxes = json!([
                { "type": "rectangle", "id": "a", "x": 0, "y": 0, "width": 100, "height": 60, "label": { "text": START } },
                { "type": "ellipse", "id": "b", "x": 300, "y": 0, "width": 100, "height": 60 },
            ]);
            self.call(json!({"action": "create", "path": name, "elements": boxes}))
                .unwrap()
        }

        fn created(&self) -> (DrawingOutput, Value) {
            self.create(FLOW)
        }
    }

    /// Saves the drawing at `path` with box `a` labeled anew, as the user's editor would.
    fn relabel(path: &Path) {
        let mut scene = Scene::load(&fs::read(path).unwrap()).unwrap();
        let label = json!({ "label": BEGIN });
        scene.update("a", label.as_object().unwrap()).unwrap();
        fs::write(path, scene.to_json()).unwrap();
    }

    #[test]
    fn a_call_works_on_what_the_open_editor_saves_when_asked() {
        let mut project = Project::new();
        project.created();
        let session = SessionRef::generate();
        project.ctx.session_id = Some(session.clone());
        let state = StateDir::from_path(project.session.cwd.join(STATE));
        project.ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state)));
        let drawing = project.path(FLOW);
        let asked = Arc::new(Mutex::new(Vec::new()));
        let _editor = {
            let (asked, drawing) = (Arc::clone(&asked), drawing.clone());
            EditorHost::new(move |request| {
                asked.lock().unwrap().push(request.paths);
                relabel(&drawing);
                Box::pin(future::ready(()))
            })
        };
        let call = DrawingTool
            .parse(&json!({"action": "read", "path": FLOW}))
            .unwrap();
        let done = smol::block_on(call.execute(&project.ctx));
        let Ok(ToolOutput::Drawing(output)) = done.output else {
            panic!("the read failed: {:?}", done.output);
        };
        assert_eq!(
            output.media.sha256,
            MediaHash::of(&fs::read(&drawing).unwrap()),
            "the call read the drawing before its editor saved"
        );
        assert_eq!(*asked.lock().unwrap(), vec![vec![drawing]]);
    }

    #[cfg(unix)]
    #[test]
    fn a_call_by_a_link_tells_the_editors_the_drawing_it_leads_to() {
        let mut project = Project::new();
        project.created();
        let session = SessionRef::generate();
        project.ctx.session_id = Some(session.clone());
        let state = StateDir::from_path(project.session.cwd.join(STATE));
        project.ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state)));
        let link = project.path(LINK);
        symlink(project.path(FLOW), &link).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let _editor = {
            let asked = Arc::clone(&asked);
            EditorHost::new(move |request| {
                asked.lock().unwrap().push(request);
                Box::pin(future::ready(()))
            })
        };
        let call = DrawingTool
            .parse(&json!({"action": "read", "path": LINK}))
            .unwrap();
        smol::block_on(call.execute(&project.ctx));
        let drawing = project.path(FLOW);
        assert_eq!(
            *asked.lock().unwrap(),
            vec![SaveRequest {
                session,
                paths: vec![drawing.clone(), link.clone()],
                named: link,
                file: drawing,
            }]
        );
    }

    #[test]
    fn a_created_drawing_is_stored_as_its_version() {
        let project = Project::new();
        let (output, value) = project.created();
        let saved = MediaHash::of(&fs::read(project.path(FLOW)).unwrap());
        assert_eq!(output.media.sha256, saved);
        assert_eq!(value["version"], saved.to_string());
        assert_eq!(value["path"], FLOW);
        assert_eq!(output.path, project.path(FLOW).display().to_string());
        assert_eq!(output.added.len(), 3, "{}", output.text);
        assert!(project.session.store.path(&saved).exists());
    }

    #[test]
    fn an_edit_that_changed_the_file_keeps_the_version_it_started_from() {
        let project = Project::new();
        let (created, _) = project.created();
        assert_eq!(created.before_media, None);
        let (read, _) = project
            .call(json!({"action": "read", "path": FLOW}))
            .unwrap();
        assert_eq!(read.before_media, None);
        let camera =
            json!({"type": "cameraUpdate", "x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0});
        let (unchanged, _) = project
            .call(json!({"action": "add", "path": FLOW, "elements": [camera]}))
            .unwrap();
        assert_eq!(unchanged.before_media, None);
        let (deleted, _) = project
            .call(json!({"action": "delete", "path": FLOW, "ids": ["a"]}))
            .unwrap();
        let before = deleted.before_media.unwrap();
        assert_eq!(before.sha256, created.media.sha256);
        assert!(project.session.store.path(&before.sha256).exists());
        assert_ne!(deleted.media.sha256, before.sha256);
    }

    /// The edit is first made on a copy to learn the version it writes, whose place in the store
    /// is then taken by a folder, so storing that version fails.
    #[test]
    fn an_edit_whose_new_version_cannot_be_stored_leaves_the_drawing_and_its_seen_version_alone() {
        let project = Project::new();
        let (created, _) = project.created();
        let original = fs::read(project.path(FLOW)).unwrap();
        let rehearsal = Project::new();
        fs::write(rehearsal.path(FLOW), &original).unwrap();
        let delete = json!({"action": "delete", "path": FLOW, "ids": ["a"]});
        let (rehearsed, _) = rehearsal.call(delete.clone()).unwrap();
        let taken = project.session.store.path(&rehearsed.media.sha256);
        fs::create_dir_all(taken.join(FLOW)).unwrap();

        assert!(project.call(delete).is_err());

        assert_eq!(fs::read(project.path(FLOW)).unwrap(), original);
        assert_eq!(
            project.session.versions.seen(&project.path(FLOW)),
            Some(created.media.sha256)
        );
    }

    #[test]
    fn an_arrow_bound_by_excalidraw_mcp_fields_binds_and_says_what_it_ignored() {
        let project = Project::new();
        project.created();
        let arrow = json!({
            "type": "arrow", "id": "ab", "x": 100, "y": 30, "points": [[0, 0], [200, 0]],
            "startBinding": { "elementId": "a", "fixedPoint": [1, 0.5] },
            "endBinding": { "elementId": "b" },
        });
        let (output, value) = project
            .call(json!({"action": "add", "path": FLOW, "elements": [arrow]}))
            .unwrap();
        let ignored = "elements[0].startBinding.fixedPoint";
        assert_eq!(value["ignored"], json!([ignored]));
        assert!(
            output
                .text
                .contains(&format!("Ignored {ignored}: {IGNORED_BECAUSE}")),
            "{}",
            output.text
        );
        let (_, read) = project
            .call(json!({"action": "read", "path": FLOW, "ids": ["ab"]}))
            .unwrap();
        assert_eq!(
            (&read["elements"][0]["start"], &read["elements"][0]["end"]),
            (&json!("a"), &json!("b"))
        );
    }

    #[test_case(json!([[0, 0], [200, 0]]), json!([]), None ; "pointing_at_its_shapes")]
    #[test_case(json!([[0, 0], [100, 200]]), json!([{ "arrow": "ab", "end": "end", "element": "b" }]), Some(r#"the end of "ab" to "b""#) ; "missing_its_end_shape")]
    fn an_arrow_end_its_line_misses_is_named_and_left_unbound(
        points: Value,
        unbound: Value,
        missed: Option<&str>,
    ) {
        let project = Project::new();
        project.created();
        let arrow = json!({
            "type": "arrow", "id": "ab", "x": 100, "y": 30, "points": points,
            "start": { "id": "a" }, "end": { "id": "b" },
        });
        let (output, value) = project
            .call(json!({"action": "add", "path": FLOW, "elements": [arrow]}))
            .unwrap();
        assert_eq!(value["unbound"], unbound);
        assert_eq!(
            output
                .text
                .lines()
                .find(|line| line.starts_with(DID_NOT_BIND)),
            missed
                .map(|end| format!("{DID_NOT_BIND} {end}: {UNBOUND_BECAUSE}."))
                .as_deref()
        );
        let file: Value = serde_json::from_slice(&fs::read(project.path(FLOW)).unwrap()).unwrap();
        let saved = file["elements"]
            .as_array()
            .unwrap()
            .iter()
            .find(|element| element["id"] == "ab")
            .unwrap();
        assert_eq!(saved["startBinding"]["elementId"], "a");
        assert_eq!(saved["endBinding"].is_null(), missed.is_some());
    }

    #[test]
    fn slides_lists_the_deck_in_present_order_without_writing() {
        let project = Project::new();
        let deck = json!([
            { "type": "slide", "name": "Goals", "notes": "Why [step] how", "elements": [
                { "type": "text", "id": "goal", "x": 100, "y": 100, "text": "Ship it", "fontSize": 48 },
                { "type": "rectangle", "id": "later", "x": 100, "y": 300, "step": 1 },
            ] },
            { "type": "slide", "id": "intro", "name": "1 Intro", "hidden": true, "elements": [
                { "type": "text", "x": 100, "y": 100, "text": "Hello", "fontSize": 48 },
            ] },
        ]);
        project
            .call(json!({"action": "create", "path": FLOW, "elements": deck}))
            .unwrap();
        let before = fs::read(project.path(FLOW)).unwrap();
        let (output, value) = project
            .call(json!({"action": "slides", "path": FLOW}))
            .unwrap();
        assert_eq!(output.action, DrawingAction::Slides);
        assert_eq!(fs::read(project.path(FLOW)).unwrap(), before);
        let listed: Vec<(Value, Value, Value, Value)> = value["slides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|slide| {
                (
                    slide["number"].clone(),
                    slide["title"].clone(),
                    slide["steps"].clone(),
                    slide["hidden"].clone(),
                )
            })
            .collect();
        assert_eq!(
            listed,
            [
                (json!(1), json!("Intro"), json!(0), json!(true)),
                (json!(2), json!("Goals"), json!(1), json!(false)),
            ]
        );
        assert_eq!(value["slides"][0]["id"], "intro");
        assert_eq!(value["slides"][1]["notes"], "Why [step] how");
        assert_eq!(value["issues"], json!([]), "{value}");
        let (_, read) = project
            .call(json!({"action": "read", "path": FLOW, "ids": ["later", "intro"]}))
            .unwrap();
        let settings: Vec<&Value> = read["elements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|element| &element["slide"])
            .collect();
        assert_eq!(
            settings,
            [&json!({ "step": 1 }), &json!({ "hidden": true })]
        );
    }

    #[test]
    fn slides_asks_as_a_read_does() {
        let call = DrawingTool
            .parse(&json!({"action": "slides", "path": FLOW}))
            .unwrap();
        assert_eq!(call.plan_mode_access(), PlanModeAccess::ReadOnly);
        assert_eq!(call.call_effect(ToolEffect::Mutating), ToolEffect::ReadOnly);
    }

    #[test]
    fn a_camera_update_alone_leaves_the_file_as_it_was() {
        let project = Project::new();
        project.created();
        let before = fs::read(project.path(FLOW)).unwrap();
        let camera = json!({"x": 0.0, "y": 0.0, "width": 800.0, "height": 600.0});
        let mut entry = camera.clone();
        entry["type"] = json!("cameraUpdate");
        let (output, value) = project
            .call(json!({"action": "add", "path": FLOW, "elements": [entry]}))
            .unwrap();
        assert_eq!(value["camera"], camera);
        assert_eq!(output.text, format!("Left {FLOW} as it was."));
        assert_eq!(fs::read(project.path(FLOW)).unwrap(), before);
    }

    #[test]
    fn a_read_only_drawing_is_read_but_never_written() {
        let project = Project::new();
        fs::write(project.path(FLOW), NEWER_FORMAT).unwrap();
        let (output, value) = project
            .call(json!({"action": "read", "path": FLOW}))
            .unwrap();
        assert!(
            value["readOnly"]
                .as_str()
                .is_some_and(|reason| reason.contains(NEWER_FORMAT_REASON)),
            "{value}"
        );
        assert!(output.text.contains(NEWER_FORMAT_REASON), "{}", output.text);
        let added = project
            .call(json!({"action": "add", "path": FLOW, "elements": [{"type": "rectangle"}]}));
        assert!(matches!(added, Err(DrawingError::ReadOnly(_))), "{added:?}");
        assert_eq!(
            fs::read_to_string(project.path(FLOW)).unwrap(),
            NEWER_FORMAT
        );
    }

    #[test]
    fn create_never_overwrites() {
        let project = Project::new();
        project.created();
        assert_eq!(
            project
                .call(json!({"action": "create", "path": FLOW}))
                .unwrap_err(),
            DrawingError::Exists(project.path(FLOW).display().to_string())
        );
    }

    fn heading(name: &str) -> String {
        format!("{REMINDER_OPEN}{CHANGED_HEADING}{name}{CHANGED_SINCE}")
    }

    #[test]
    fn a_turn_starts_with_what_changed_since_the_last_call() {
        let project = Project::new();
        project.created();
        assert_eq!(project.changed(), Vec::<String>::new());
        project.relabel_elsewhere(FLOW);
        let reminders = project.changed();
        assert_eq!(reminders.len(), 1, "{reminders:?}");
        assert!(reminders[0].starts_with(&heading(FLOW)), "{}", reminders[0]);
        assert!(
            reminders[0].contains(&format!("\"{BEGIN}\" (was \"{START}\")")),
            "{}",
            reminders[0]
        );
        assert!(reminders[0].ends_with(REMINDER_CLOSE), "{}", reminders[0]);
        assert_eq!(project.changed(), Vec::<String>::new());
    }

    #[test_case(Effect::Ask ; "one_the_rules_ask_about")]
    #[test_case(Effect::Deny ; "one_the_rules_deny")]
    fn a_turn_start_skips_a_drawing_the_agent_may_not_read_unasked(effect: Effect) {
        let project = Project::under(vec![PermissionRule {
            tool: ToolKey::native(NAME),
            scope: Some(FLOW.to_owned()),
            effect,
        }]);
        project.created();
        let seen = project.session.versions.all();
        project.relabel_elsewhere(FLOW);
        assert_eq!(project.changed(), Vec::<String>::new());
        assert_eq!(project.session.versions.all(), seen);
    }

    fn garbled(project: &Project) {
        fs::write(project.path(FLOW), NOT_JSON).unwrap();
    }

    fn past_the_bound(project: &Project) {
        fs::OpenOptions::new()
            .write(true)
            .open(project.path(FLOW))
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
    }

    #[test_case(garbled ; "garbled")]
    #[test_case(past_the_bound ; "past_the_size_bound")]
    fn a_drawing_that_can_no_longer_be_read_is_noted_once(spoil: fn(&Project)) {
        let project = Project::new();
        project.created();
        spoil(&project);
        let reminders = project.changed();
        assert_eq!(reminders.len(), 1, "{reminders:?}");
        assert!(
            reminders[0].starts_with(&format!("{}\n{UNREADABLE}", heading(FLOW))),
            "{}",
            reminders[0]
        );
        assert_eq!(project.changed(), Vec::<String>::new());
    }

    #[test]
    fn a_drawing_saved_in_a_newer_format_is_noted_read_only() {
        let project = Project::new();
        project.created();
        let path = project.path(FLOW);
        let mut file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        file["version"] = json!(3);
        fs::write(&path, file.to_string()).unwrap();
        let reminders = project.changed();
        assert_eq!(reminders.len(), 1, "{reminders:?}");
        assert!(
            reminders[0].starts_with(&format!("{}\n{READ_ONLY_NOW}", heading(FLOW))),
            "{}",
            reminders[0]
        );
        assert!(
            reminders[0].contains(NEWER_FORMAT_REASON),
            "{}",
            reminders[0]
        );
    }

    #[test]
    fn a_turn_start_reports_a_few_drawings_in_full_and_names_the_rest() {
        let project = Project::new();
        let names: Vec<String> = (0..MAX_REPORTED + 2)
            .map(|index| format!("flow{index}.excalidraw"))
            .collect();
        for name in &names {
            project.create(name);
            project.relabel_elsewhere(name);
        }
        let (full, rest) = names.split_at(MAX_REPORTED);
        let reminders = project.changed();
        assert_eq!(reminders.len(), MAX_REPORTED + 1, "{reminders:?}");
        for (reminder, name) in reminders.iter().zip(full) {
            assert!(reminder.starts_with(&heading(name)), "{reminder}");
        }
        let more = &reminders[MAX_REPORTED];
        assert!(
            more.starts_with(&format!("{REMINDER_OPEN}# {} {MORE_CHANGED}", rest.len())),
            "{more}"
        );
        assert!(
            rest.iter()
                .all(|name| more.contains(&Value::from(name.as_str()).to_string())),
            "{more}"
        );
        let later = project.changed();
        assert_eq!(later.len(), rest.len(), "{later:?}");
        for (reminder, name) in later.iter().zip(rest) {
            assert!(reminder.starts_with(&heading(name)), "{reminder}");
        }
    }

    #[test_case("flow.json" ; "json")]
    #[test_case("flow.svg" ; "svg")]
    fn only_excalidraw_is_opened(name: &str) {
        let project = Project::new();
        fs::write(project.path(name), NEWER_FORMAT).unwrap();
        assert_eq!(
            project
                .call(json!({"action": "read", "path": name}))
                .unwrap_err(),
            DrawingError::NotExcalidraw(project.path(name).display().to_string())
        );
    }

    #[test]
    fn a_file_past_the_size_bound_is_refused() {
        let project = Project::new();
        fs::File::create(project.path(FLOW))
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert!(matches!(
            project.call(json!({"action": "read", "path": FLOW})),
            Err(DrawingError::TooLarge { .. })
        ));
    }

    #[test]
    fn a_save_over_a_file_that_changed_since_the_call_read_it_is_refused() {
        let project = Project::new();
        project.created();
        let path = project.path(FLOW);
        let read = fs::read(&path).unwrap();
        project
            .call(json!({"action": "update", "path": FLOW, "id": "b", "props": {"x": 400}}))
            .unwrap();
        let theirs = fs::read(&path).unwrap();
        assert_eq!(
            replace(&path, &read, &read).unwrap_err(),
            DrawingError::Stale
        );
        assert_eq!(fs::read(&path).unwrap(), theirs);
    }

    #[cfg(unix)]
    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;

        fs::metadata(path).unwrap().permissions().mode() & PERMISSION_BITS
    }

    #[cfg(unix)]
    #[test]
    fn a_new_drawing_is_open_to_its_owner_only() {
        let project = Project::new();
        project.created();
        assert_eq!(mode(&project.path(FLOW)), NEW_FILE_MODE);
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_keeps_the_permissions_of_the_file_it_loaded() {
        use std::os::unix::fs::PermissionsExt;

        let project = Project::new();
        project.created();
        fs::set_permissions(project.path(FLOW), fs::Permissions::from_mode(SHARED_MODE)).unwrap();
        project
            .call(json!({"action": "delete", "path": FLOW, "ids": ["b"]}))
            .unwrap();
        assert_eq!(mode(&project.path(FLOW)), SHARED_MODE);
    }

    fn climbing(project: &Project) -> &'static str {
        fs::create_dir(project.path("sub")).unwrap();
        "sub/../flow.excalidraw"
    }

    #[cfg(unix)]
    fn linked(project: &Project) -> &'static str {
        fs::create_dir(project.path("real")).unwrap();
        std::os::unix::fs::symlink(project.path("real"), project.path("linked")).unwrap();
        "linked/flow.excalidraw"
    }

    #[cfg_attr(unix, test_case(linked, "real/flow.excalidraw" ; "through_a_linked_folder"))]
    #[test_case(climbing, FLOW ; "through_a_parent_folder")]
    fn a_drawing_named_by_a_roundabout_path_is_saved_as_its_file(
        reach: fn(&Project) -> &'static str,
        file: &str,
    ) {
        let project = Project::new();
        let name = reach(&project);
        project.create(name);
        let (output, _) = project
            .call(json!({"action": "update", "path": name, "id": "b", "props": {"x": 400}}))
            .unwrap();
        let file = project.path(file);
        assert_eq!(output.path, file.display().to_string());
        assert_eq!(
            output.media.sha256,
            MediaHash::of(&fs::read(&file).unwrap())
        );
    }

    #[cfg(unix)]
    fn fifo(project: &Project) {
        let made = std::process::Command::new(MKFIFO)
            .arg(project.path(FLOW))
            .status()
            .unwrap();
        assert!(made.success());
    }

    fn folder(project: &Project) {
        fs::create_dir(project.path(FLOW)).unwrap();
    }

    #[cfg_attr(unix, test_case(fifo ; "a_fifo"))]
    #[test_case(folder ; "a_folder")]
    fn a_path_that_names_no_regular_file_is_refused(make: fn(&Project)) {
        let project = Project::new();
        make(&project);
        assert_eq!(
            project
                .call(json!({"action": "read", "path": FLOW}))
                .unwrap_err(),
            DrawingError::NotAFile(project.path(FLOW).display().to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_swapped_in_after_the_path_was_resolved_is_not_followed() {
        let project = Project::new();
        project.created();
        let call = DrawingCall::parse(&json!({"action": "read", "path": FLOW})).unwrap();
        let path = locate(FLOW, &project.session.cwd, call.action).unwrap();
        let moved = project.path(MOVED);
        fs::rename(project.path(FLOW), &moved).unwrap();
        std::os::unix::fs::symlink(&moved, project.path(FLOW)).unwrap();
        assert!(matches!(
            project.session.run(&call, &path),
            Err(DrawingError::Io(_))
        ));
    }
}
