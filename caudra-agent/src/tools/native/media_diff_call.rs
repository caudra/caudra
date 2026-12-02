//! The `diff` call of the `drawing` and `sheet` tools: what changed in a drawing or a workbook
//! since another file of its kind, a git revision, or a version an earlier call returned, told as
//! the summary [`crate::media_diff`] writes. It reads, so it asks as a file read does, for each
//! file it reads.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use caudra_files::scm::repo::{Repo, ScmError};
use caudra_storage::StateDir;
use caudra_storage::id::{SessionId, SessionRef};
use caudra_storage::media::{MediaHash, MediaStore};
use caudra_storage::paths::incremental_canonicalize;
use serde_json::{Value, json};

use crate::code::drawing::{read_drawing, require_excalidraw};
use crate::code::editors;
use crate::code::sheet::{read_workbook, require_xlsx};
use crate::media_diff::{MediaKind, summarize};
use crate::permissions::{
    PermissionAuthorityProfile, PermissionResourceAccess, PermissionResourceKind, PermissionRisk,
    filesystem_permission_resource,
};
use crate::session::shown_media::session_shows_file;
use crate::tools::native::{drawing, sheet};
use crate::tools::registry::{
    BoxFuture, ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionIntent,
    PermissionScopes, PlanModeAccess, ToolEffect, ToolError, ToolExecResult, ToolFailure,
    ToolInvocation,
};
use crate::tools::{ToolContext, relative_path, resolve_path};
use crate::types::{TextOutput, ToolOutput};

pub(crate) const ACTION: &str = "diff";
pub(crate) const AGAINST_FIELD: &str = "against";
const PATH_FIELD: &str = "path";
const VERSION_FIELD: &str = "version";
const UNTRUSTED_FIELD: &str = "untrusted";
const SUMMARY_FIELD: &str = "summary";
const COUNTS_FIELD: &str = "counts";
const DEFAULT_AGAINST: &str = "HEAD";
const AGAINST_SHAPE: &str =
    "against must be a path, a git revision, a version, or what an earlier call returned";
const NOT_KEPT: &str = "is not a version this session shows";
const TOO_LARGE: &str = "is larger than a diff reads:";
const NO_STATE: &str = "the state directory is unavailable, so no version is kept";

/// What a `diff` call compares the file with.
#[derive(Clone, Debug, PartialEq)]
enum Against {
    /// Another file of the same kind, as the call named it.
    File(String),
    /// A commit git understands, such as `HEAD` or `main~2`.
    Revision(String),
    /// A version an earlier call returned, kept in the media store.
    Version(MediaHash),
}

impl Against {
    /// What `value` names: a version, a file of `kind` by its extension, or else a revision. A
    /// handle an earlier call returned names its version, or its path when it has none.
    fn parse(kind: MediaKind, value: Option<&Value>) -> Result<Self, ParseError> {
        let named = match value {
            None | Some(Value::Null) => DEFAULT_AGAINST,
            Some(Value::String(named)) => named,
            Some(Value::Object(handle)) => handle
                .get(VERSION_FIELD)
                .or_else(|| handle.get(PATH_FIELD))
                .and_then(Value::as_str)
                .ok_or_else(|| ParseError::custom(AGAINST_SHAPE.to_owned()))?,
            Some(_) => return Err(ParseError::custom(AGAINST_SHAPE.to_owned())),
        };
        Ok(match named.parse() {
            Ok(version) => Self::Version(version),
            Err(_) if MediaKind::of(named) == Some(kind) => Self::File(named.to_owned()),
            Err(_) => Self::Revision(named.to_owned()),
        })
    }

    fn shown(&self) -> &str {
        match self {
            Self::File(named) | Self::Revision(named) => named,
            Self::Version(version) => version.as_str(),
        }
    }
}

/// The files a call reads, settled once before it asks: the file, and the other when it compares
/// two.
#[derive(Clone, Debug)]
struct Files {
    path: PathBuf,
    other: Option<PathBuf>,
}

pub(crate) struct DiffCall {
    kind: MediaKind,
    raw_path: String,
    against: Against,
    files: OnceLock<Files>,
}

impl DiffCall {
    pub(crate) fn parse(
        kind: MediaKind,
        raw_path: String,
        input: &Value,
    ) -> Result<Self, ParseError> {
        Ok(Self {
            kind,
            raw_path,
            against: Against::parse(kind, input.get(AGAINST_FIELD))?,
            files: OnceLock::new(),
        })
    }

    async fn files(&self, ctx: &ToolContext) -> Result<&Files, ToolError> {
        if let Some(files) = self.files.get() {
            return Ok(files);
        }
        let (kind, raw, against, cwd) = (
            self.kind,
            self.raw_path.clone(),
            self.against.clone(),
            ctx.permissions.project_cwd(),
        );
        let files = smol::unblock(move || {
            Ok::<_, ToolError>(Files {
                path: locate(kind, &raw, &cwd)?,
                other: match &against {
                    Against::File(named) => Some(locate(kind, named, &cwd)?),
                    Against::Revision(_) | Against::Version(_) => None,
                },
            })
        })
        .await?;
        Ok(self.files.get_or_init(|| files))
    }

    fn read_paths(&self) -> Vec<PathBuf> {
        self.files
            .get()
            .map(|files| [Some(&files.path), files.other.as_ref()])
            .into_iter()
            .flatten()
            .flatten()
            .cloned()
            .collect()
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ToolFailure::InvalidInput, message.into())
}

/// The canonical path of the file of `kind` that `raw` names from `cwd`.
fn locate(kind: MediaKind, raw: &str, cwd: &Path) -> Result<PathBuf, ToolError> {
    let named = resolve_path(raw, cwd).map_err(invalid)?;
    let path = incremental_canonicalize(Path::new(&named))
        .ok_or_else(|| invalid(format!("{named} cannot be resolved")))?;
    match kind {
        MediaKind::Drawing => require_excalidraw(&path).map_err(drawing::tool_error)?,
        MediaKind::Workbook => require_xlsx(&path).map_err(sheet::tool_error)?,
    }
    Ok(path)
}

fn read(kind: MediaKind, path: &Path) -> Result<Vec<u8>, ToolError> {
    match kind {
        MediaKind::Drawing => read_drawing(path).map_err(drawing::tool_error),
        MediaKind::Workbook => read_workbook(path).map_err(sheet::tool_error),
    }
}

fn scm_error(error: ScmError) -> ToolError {
    let failure = match error {
        ScmError::UnknownCommit(_) | ScmError::NotARepository(_) => ToolFailure::InvalidInput,
        _ => ToolFailure::Other,
    };
    ToolError::new(failure, error.to_string())
}

/// The bytes of the file at `path` in the commit `revision` names in the repository holding it,
/// `None` when that commit has no such file.
fn at_revision(path: &Path, revision: &str) -> Result<Option<Vec<u8>>, ToolError> {
    let folder = path.parent().unwrap_or(path);
    let repo = Repo::discover(folder).map_err(scm_error)?;
    let workdir = fs::canonicalize(repo.workdir())
        .map_err(|error| ToolError::new(ToolFailure::Other, error.to_string()))?;
    let relative = path
        .strip_prefix(&workdir)
        .map_err(|_| scm_error(ScmError::NotARepository(path.to_path_buf())))?;
    let relative: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    repo.revision_bytes(revision, &relative.join("/"))
        .map_err(scm_error)
}

/// The stored `version` of a file of `kind`, which `session` must already show: knowing a hash
/// grants nothing. A version over the kind's limit is refused before it is read whole.
fn kept(
    kind: MediaKind,
    state: Option<&StateDir>,
    session: Option<SessionId>,
    version: &MediaHash,
) -> Result<Vec<u8>, ToolError> {
    let state = state.ok_or_else(|| ToolError::new(ToolFailure::Other, NO_STATE))?;
    let not_kept = || invalid(format!("{version} {NOT_KEPT}"));
    let session = session.ok_or_else(not_kept)?;
    if !session_shows_file(state, session, version) {
        return Err(not_kept());
    }
    let file = fs::File::open(MediaStore::new(state).path(version)).map_err(|_| not_kept())?;
    let max = kind.max_bytes();
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| not_kept())?;
    if bytes.len() as u64 > max {
        return Err(invalid(format!("{version} {TOO_LARGE} {max} bytes")));
    }
    match MediaHash::of(&bytes) == *version {
        true => Ok(bytes),
        false => Err(not_kept()),
    }
}

impl ToolInvocation for DiffCall {
    fn start_header(&self, root: &Path) -> HeaderFuture {
        HeaderFuture::Ready(HeaderResult::plain(format!(
            "{ACTION} {} against {}",
            relative_path(&self.raw_path, root),
            self.against.shown()
        )))
    }

    fn mutation_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        Vec::new()
    }

    fn read_targets(&self, _ctx: &ToolContext) -> Vec<PathBuf> {
        self.read_paths()
    }

    fn plan_mode_access(&self) -> PlanModeAccess {
        PlanModeAccess::ReadOnly
    }

    fn call_effect(&self, _registered: ToolEffect) -> ToolEffect {
        ToolEffect::ReadOnly
    }

    fn permission_scopes<'a>(
        &'a self,
        _ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Option<PermissionScopes>> {
        let scopes = self.files.get().map(|_| PermissionScopes {
            scopes: self
                .read_paths()
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            ..PermissionScopes::default()
        });
        Box::pin(std::future::ready(scopes))
    }

    /// Asks to read each file the call reads. A revision's side is read from the repository that
    /// holds the file, and a version's from what an earlier call read.
    fn preflight<'a>(
        &'a self,
        ctx: &'a ToolContext,
    ) -> BoxFuture<'a, Result<Option<PermissionIntent>, ToolError>> {
        Box::pin(async move {
            if !drawing::available(ctx) {
                return Err(ToolError::new(ToolFailure::Other, drawing::UNAVAILABLE));
            }
            self.files(ctx).await?;
            let paths = self.read_paths();
            let cwd = ctx.permissions.project_cwd();
            let resources = paths
                .iter()
                .map(|path| {
                    filesystem_permission_resource(
                        PermissionResourceKind::File,
                        path,
                        PermissionResourceAccess::Read,
                        &cwd,
                    )
                })
                .collect();
            let scopes = PermissionScopes {
                scopes: paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect(),
                ..PermissionScopes::default()
            };
            Ok(Some(
                PermissionIntent::new(scopes, resources, PermissionRisk::Low).with_authority(
                    PermissionAuthorityProfile::Filesystem {
                        input_pointers: Vec::new(),
                    },
                ),
            ))
        })
    }

    fn execute<'a>(self: Box<Self>, ctx: &'a ToolContext) -> ExecFuture<'a> {
        Box::pin(async move {
            let files = match self.files(ctx).await {
                Ok(files) => files.clone(),
                Err(error) => return ToolExecResult::failed(error.failure, error.message),
            };
            editors::saved_before(ctx, &self.raw_path, files.path.clone(), files.other.clone())
                .await;
            let state = ctx
                .tool_output_store
                .as_deref()
                .map(|outputs| outputs.state_dir().clone());
            let session = ctx.session_id.as_ref().map(SessionRef::id);
            let shown = relative_path(
                &files.path.to_string_lossy(),
                &ctx.permissions.project_cwd(),
            );
            let hosted = ctx.hosted.clone();
            let compared = smol::unblock(move || {
                let new = read(self.kind, &files.path)?;
                let old = match &self.against {
                    Against::File(_) => files
                        .other
                        .as_deref()
                        .map(|other| read(self.kind, other))
                        .transpose()?,
                    Against::Revision(revision) => at_revision(&files.path, revision)?,
                    Against::Version(version) => {
                        Some(kept(self.kind, state.as_ref(), session, version)?)
                    }
                };
                let summary = summarize(self.kind, old.as_deref(), Some(&new))
                    .map_err(|error| invalid(error.to_string()))?;
                let value = json!({
                    PATH_FIELD: shown,
                    AGAINST_FIELD: self.against.shown(),
                    UNTRUSTED_FIELD: true,
                    SUMMARY_FIELD: summary.text,
                    COUNTS_FIELD: summary.counts,
                });
                Ok::<_, ToolError>((value, summary.text))
            })
            .await;
            match compared {
                Ok((value, text)) => {
                    if let Some(hosted) = hosted {
                        hosted.offer(value);
                    }
                    ToolExecResult::from(Ok(ToolOutput::Plain(TextOutput::from(text))))
                }
                Err(error) => ToolExecResult::failed(error.failure, error.message),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::sync::Arc;

    use caudra_storage::media::StoredMedia;
    use caudra_storage::tool_outputs::ToolOutputStore;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::media_diff::tests::xlsx;
    use crate::session::live_media::LiveMedia;
    use crate::tools::native::drawing::DrawingTool;
    use crate::tools::native::sheet::SheetTool;
    use crate::tools::registry::Tool;
    use crate::tools::test_support::stub_ctx_in;
    use crate::types::{AgentEvent, Envelope, ToolDoneEvent};

    const FLOW: &str = "flow.excalidraw";
    const OTHER: &str = "other.excalidraw";
    const BOOK: &str = "budget.xlsx";
    const OTHER_BOOK: &str = "before.xlsx";
    const STATE: &str = "state";
    const MOVED: &str = "changed rectangle #a: moved +40, 0";
    const ADDED: &str = "added rectangle #a";
    const RECOMPUTED: &str = "A1: 120 → 145";
    const UNKNOWN_COMMIT: &str = "no commit is named";
    const GIT_NAME: &str = "Caudra Test";
    const GIT_EMAIL: &str = "test@caudra.invalid";
    const SHOWN_CALL: &str = "render-1";
    const SHOWN_TOOL: &str = "render";

    struct Project {
        dir: TempDir,
        ctx: ToolContext,
    }

    impl Project {
        fn new() -> Self {
            let dir = TempDir::new().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let mut ctx = stub_ctx_in(&root, Vec::new());
            let state = StateDir::from_path(root.join(STATE));
            ctx.tool_output_store = Some(Arc::new(ToolOutputStore::new(state)));
            ctx.session_id = Some(SessionRef::from_id(SessionId::generate()));
            Self { dir, ctx }
        }

        fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        fn state(&self) -> StateDir {
            StateDir::from_path(self.root().join(STATE))
        }

        fn session(&self) -> SessionId {
            self.ctx.session_id.as_ref().unwrap().id()
        }

        /// Has `session` show `version`, as a call's result it ran does, while the answer lives.
        fn shown_to(&self, session: SessionId, version: &MediaHash) -> LiveMedia {
            let live = LiveMedia::new(self.state(), session);
            let output = ToolOutput::HtmlRender {
                media: StoredMedia {
                    sha256: version.clone(),
                    bytes: 1,
                    width: None,
                    height: None,
                },
                title: None,
                bytes: 1,
            };
            let done = ToolDoneEvent {
                output,
                ..ToolDoneEvent::success(SHOWN_CALL.into(), Arc::from(SHOWN_TOOL), "")
            };
            live.observe(&Envelope {
                event: AgentEvent::ToolDone(Box::new(done)),
                subagent: None,
                run_id: 1,
                task: None,
            });
            live
        }

        fn write(&self, name: &str, bytes: &[u8]) {
            fs::write(self.root().join(name), bytes).unwrap();
        }

        fn git(&self, args: &[&str]) {
            let status = Command::new("git")
                .args(args)
                .current_dir(self.root())
                .env("GIT_CONFIG_GLOBAL", self.root().join(STATE))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_AUTHOR_NAME", GIT_NAME)
                .env("GIT_AUTHOR_EMAIL", GIT_EMAIL)
                .env("GIT_COMMITTER_NAME", GIT_NAME)
                .env("GIT_COMMITTER_EMAIL", GIT_EMAIL)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }

        fn diff(&self, tool: &dyn Tool, input: Value) -> Result<String, String> {
            let call = tool.parse(&input).map_err(|error| error.to_string())?;
            match smol::block_on(call.execute(&self.ctx)).output? {
                ToolOutput::Plain(output) => Ok(output.text),
                other => panic!("a diff answers in text: {other:?}"),
            }
        }

        fn drawing_diff(&self, against: Value) -> Result<String, String> {
            self.diff(
                &DrawingTool,
                json!({"action": ACTION, PATH_FIELD: FLOW, AGAINST_FIELD: against}),
            )
        }
    }

    fn drawing(x: i32) -> Vec<u8> {
        json!({
            "type": "excalidraw",
            "version": 2,
            "source": "test",
            "elements": [{"id": "a", "type": "rectangle", "x": x, "y": 0, "width": 100, "height": 60}],
            "appState": {},
            "files": {},
        })
        .to_string()
        .into_bytes()
    }

    #[test]
    fn a_drawing_is_compared_with_another_file_read_with_permission_to_read_both() {
        let project = Project::new();
        project.write(FLOW, &drawing(40));
        project.write(OTHER, &drawing(0));
        let input = json!({"action": ACTION, PATH_FIELD: FLOW, AGAINST_FIELD: OTHER});
        let call = DrawingTool.parse(&input).unwrap();

        let intent = smol::block_on(call.preflight(&project.ctx))
            .unwrap()
            .unwrap();

        let both = vec![project.root().join(FLOW), project.root().join(OTHER)];
        assert_eq!(call.read_targets(&project.ctx), both);
        assert!(call.mutation_targets(&project.ctx).is_empty());
        assert_eq!(intent.scopes.scopes.len(), both.len());
        assert_eq!(call.call_effect(ToolEffect::Mutating), ToolEffect::ReadOnly);
        assert!(project.drawing_diff(json!(OTHER)).unwrap().contains(MOVED));
    }

    #[test_case(true, MOVED ; "a committed drawing")]
    #[test_case(false, ADDED ; "a drawing the revision lacks")]
    fn a_drawing_is_compared_with_a_git_revision(committed: bool, expected: &str) {
        let project = Project::new();
        project.git(&["init", "-q"]);
        project.write(FLOW, &drawing(0));
        if committed {
            project.git(&["add", FLOW]);
        }
        project.git(&["commit", "-q", "--allow-empty", "-m", "first"]);
        project.write(FLOW, &drawing(40));

        let summary = project.drawing_diff(Value::Null).unwrap();

        assert!(summary.contains(expected), "{summary}");
        let unknown = project.drawing_diff(json!("no-such-branch")).unwrap_err();
        assert!(unknown.contains(UNKNOWN_COMMIT), "{unknown}");
    }

    #[test]
    fn a_drawing_is_compared_with_a_version_an_earlier_call_returned() {
        let project = Project::new();
        let before = MediaStore::new(&project.state())
            .put(&drawing(0))
            .unwrap()
            .sha256;
        project.write(FLOW, &drawing(40));
        let _shown = project.shown_to(project.session(), &before);

        let handle = json!({PATH_FIELD: FLOW, VERSION_FIELD: before.as_str()});
        let summary = project.drawing_diff(handle).unwrap();

        assert!(summary.contains(MOVED), "{summary}");
        let forgotten = MediaHash::of(b"never kept");
        let _forgotten_shown = project.shown_to(project.session(), &forgotten);
        let refused = project.drawing_diff(json!(forgotten.as_str())).unwrap_err();
        assert!(refused.ends_with(NOT_KEPT), "{refused}");
        let stored = MediaStore::new(&project.state()).path(&forgotten);
        fs::create_dir_all(stored.parent().unwrap()).unwrap();
        fs::write(stored, drawing(0)).unwrap();
        let altered = project.drawing_diff(json!(forgotten.as_str())).unwrap_err();
        assert!(altered.ends_with(NOT_KEPT), "{altered}");
    }

    #[test]
    fn a_version_another_session_shows_is_refused_by_hash_and_by_handle_until_this_one_shows_it() {
        let mut project = Project::new();
        let before = MediaStore::new(&project.state())
            .put(&drawing(0))
            .unwrap()
            .sha256;
        project.write(FLOW, &drawing(40));
        let _other = project.shown_to(SessionId::generate(), &before);
        let bare = json!(before.as_str());
        let forged = json!({PATH_FIELD: OTHER, VERSION_FIELD: before.as_str()});

        for against in [&bare, &forged] {
            let refused = project.drawing_diff(against.clone()).unwrap_err();
            assert!(refused.ends_with(NOT_KEPT), "{refused}");
        }
        let _shown = project.shown_to(project.session(), &before);
        assert!(project.drawing_diff(bare.clone()).unwrap().contains(MOVED));
        project.ctx.session_id = None;
        let unknown = project.drawing_diff(bare).unwrap_err();
        assert!(unknown.ends_with(NOT_KEPT), "{unknown}");
    }

    #[test]
    fn a_shown_version_over_the_limit_is_refused_before_it_is_read_whole() {
        let project = Project::new();
        let version = MediaHash::of(&drawing(0));
        let stored = MediaStore::new(&project.state()).path(&version);
        fs::create_dir_all(stored.parent().unwrap()).unwrap();
        let file = fs::File::create(&stored).unwrap();
        file.set_len(MediaKind::Drawing.max_bytes() * 2).unwrap();
        project.write(FLOW, &drawing(40));
        let _shown = project.shown_to(project.session(), &version);

        let refused = project.drawing_diff(json!(version.as_str())).unwrap_err();

        assert!(refused.contains(TOO_LARGE), "{refused}");
    }

    #[test]
    fn a_workbook_is_compared_in_the_engine() {
        let project = Project::new();
        project.write(BOOK, &xlsx(&[(1, 1, "145")]));
        project.write(OTHER_BOOK, &xlsx(&[(1, 1, "120")]));

        let summary = project
            .diff(
                &SheetTool,
                json!({"action": ACTION, "book": {PATH_FIELD: BOOK}, AGAINST_FIELD: OTHER_BOOK}),
            )
            .unwrap();

        assert!(summary.contains(RECOMPUTED), "{summary}");
    }

    #[test_case(json!(7) ; "a number")]
    #[test_case(json!({"name": OTHER}) ; "a handle without a path or version")]
    fn against_must_name_something(against: Value) {
        let input = json!({"action": ACTION, PATH_FIELD: FLOW, AGAINST_FIELD: against});
        let refused = DrawingTool.parse(&input).err().unwrap();
        assert!(refused.to_string().contains(AGAINST_SHAPE), "{refused}");
    }

    #[test_case(Some(OTHER), Against::File(OTHER.to_owned()) ; "a file of the kind")]
    #[test_case(Some(BOOK), Against::Revision(BOOK.to_owned()) ; "a file of another kind")]
    #[test_case(None, Against::Revision(DEFAULT_AGAINST.to_owned()) ; "nothing")]
    fn against_names_a_file_by_its_extension(named: Option<&str>, expected: Against) {
        let value = named.map(Value::from);
        assert_eq!(
            Against::parse(MediaKind::Drawing, value.as_ref()).unwrap(),
            expected
        );
    }
}
