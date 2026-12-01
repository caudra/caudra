//! How a node resolves what a controller across a link asks by intent: from the config,
//! workspace and plugins the node runs the session with, as a TUI running the session itself
//! resolves what its user does.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use caudra_agent::headless::{Live, RemoteDirectories};
use caudra_agent::mcp::McpHandle;
use caudra_agent::mentions::{Mention, MentionTarget};
use caudra_agent::native::{BUFFER_CLICK_ACTION, FromWire};
use caudra_agent::prompt::profile::PromptProfileCatalog;
use caudra_agent::session::choice::{ModelChoice, Reasoning};
use caudra_agent::session::control::{
    ForkedSession, HostImplemented, PlanImplementation, SessionModel, SessionSettings, Transition,
    WorkspaceRebindTarget,
};
use caudra_agent::session::shown_media::session_shows_file;
use caudra_agent::tools::ToolRegistry;
use caudra_agent::tools::native::plan::{PlanTarget, local_plan_path};
use caudra_agent::{AgentConfig, AgentInput, AgentMode, ImageSource, Message, SettingsChange};
use caudra_config::{fail_closed_permissions, try_load_permissions};
use caudra_providers::{ContentBlock, DocumentSource, ThinkingConfig};
use caudra_storage::StateDir;
use caudra_storage::id::SessionId;
use caudra_storage::media::{MediaHash, MediaStore};
use caudra_storage::sessions::{PermissionMode, private_sessions};
use caudra_storage::thinking::StoredThinking;
use smol::future;

use super::host::{CLICK_BUFFER, HostIntents, Resolving};
use super::rpc::{WireDocument, WirePrompt, WireTransition};
use crate::policy::{PolicySource, capped_mode};
use crate::session::LiveMode;
use crate::tabs::Privacy;

/// Why a host refuses what only its own Lua runs, after the intent's name (S3).
pub const NO_HOST_LUA: &str = "needs the host's Lua, and this host runs none";
pub const FORK_ADOPTION_INTENT: &str = "A fork's adoption";
pub const IMPLEMENT_INTENT: &str = "A plan's implementation in a fresh session";
pub const BUFFER_ACTION_INTENT: &str = "A buffer action";
/// Why a mention is refused, after the mention as typed.
pub const NOT_ON_HOST: &str = "names a path the host does not have";
pub const LOCAL_ON_REMOTE: &str =
    "names a path on the host, and the session works in a remote workspace";
pub const REMOTE_ON_LOCAL: &str =
    "names a path in a remote workspace, and the session works on the host";
/// Why a plan is refused, after its path: the session reads no plan file there.
pub const PLAN_NOT_ON_HOST: &str = "names no plan file the session reads on the host";
/// Why an image is refused: it came as a reference to a media store the host does not hold.
pub const IMAGE_NOT_HELD: &str = "An image reached the host without its bytes";
/// Why a PDF is refused, after its name: it came without its bytes.
pub const DOCUMENT_NOT_HELD: &str = "reached the host without its bytes";

/// What only the host's own Lua runs for a controller across a link, never the client's (S3).
/// The front end that runs the host's plugins supplies it.
pub trait HostLua: Send + Sync {
    /// Clicks the live buffer `buffer_id` at `row` as the host's own front end does. False
    /// when no plugin of the host holds a handler for it.
    fn click(&self, buffer_id: u64, row: usize) -> Resolving<bool>;
    /// Opens `fork` as the host's own front end opens a fork it asked for, answering the
    /// session it became.
    fn adopt_fork(&self, fork: ForkedSession) -> Resolving<SessionId>;
    /// Starts `handoff` in a fresh session as the host's own front end starts a Clear and
    /// implement beside a busy session, answering the session it started.
    fn implement(&self, handoff: HostPlanHandoff) -> Resolving<HostImplemented>;
}

/// A plan a controller across a link hands from a session to a fresh one: the run it starts
/// with, resolved as the link's prompt, the directory the session works in, and the cap of the
/// link that asked, which the fresh session never runs above.
pub struct HostPlanHandoff {
    pub input: AgentInput,
    pub plan: PlanImplementation,
    pub cwd: PathBuf,
    pub max_permission_mode: Option<PermissionMode>,
}

impl HostPlanHandoff {
    /// The mode the fresh session runs in: `current`, lowered to the link's cap.
    pub fn permission_mode(&self, current: PermissionMode) -> PermissionMode {
        self.max_permission_mode
            .as_ref()
            .map_or(current.clone(), |cap| capped_mode(current, cap))
    }
}

/// Resolves the intents of a session's link controllers from what the node runs it with.
#[derive(Clone)]
pub struct NodeIntents {
    session: Arc<NodeSession>,
    policy: Option<PolicySource>,
}

/// What the node runs one session with.
pub(crate) struct NodeSession {
    pub(crate) models: ModelChoice,
    pub(crate) mode: LiveMode,
    pub(crate) cwd: PathBuf,
    pub(crate) remote: bool,
    /// How a move within the session's remote workspace resolves, `None` for a session on
    /// the host.
    pub(crate) directories: Option<RemoteDirectories>,
    pub(crate) storage: StateDir,
    pub(crate) session: SessionId,
    pub(crate) config: AgentConfig,
    pub(crate) prompt_profiles: Arc<PromptProfileCatalog>,
    pub(crate) registry: Arc<ToolRegistry>,
    pub(crate) mcp: Live<McpHandle>,
    pub(crate) lua: Option<Arc<dyn HostLua>>,
    pub(crate) privacy: Privacy,
}

impl From<NodeSession> for NodeIntents {
    fn from(session: NodeSession) -> Self {
        Self {
            session: Arc::new(session),
            policy: None,
        }
    }
}

impl NodeIntents {
    /// These intents, each held to `policy` as a link's requests are.
    pub fn under(self, policy: Option<PolicySource>) -> Self {
        Self { policy, ..self }
    }
}

impl NodeSession {
    /// The input a prompt runs as. The session's own mode, level and speed apply to it as they
    /// do to a prompt the node's own front end drafted. Each mention must name what the session
    /// reaches on the host, and each image and PDF must carry its bytes (S5), but for an image of
    /// a file the session already shows.
    fn input(&self, prompt: WirePrompt) -> Result<AgentInput, String> {
        let WirePrompt {
            text,
            message_id,
            mut images,
            documents,
            mentions,
            commits,
            paste_ranges,
            plan,
            preamble,
            prompt,
        } = prompt;
        let documents = documents
            .into_iter()
            .map(document)
            .collect::<Result<_, _>>()?;
        let mentions = mentions
            .into_iter()
            .map(|mention| reached(mention, &self.cwd, self.remote))
            .collect::<Result<_, _>>()?;
        let mut preamble = preamble
            .into_iter()
            .map(Message::from_wire)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| error.to_string())?;
        hold_all(&mut images, &mut preamble, &self.storage, self.session)?;
        let mode = self.mode.get();
        Ok(AgentInput {
            paste_ranges,
            message: text,
            message_id,
            plan: plan.or_else(|| mode.plan_target()),
            mode,
            images,
            documents,
            mentions,
            commits,
            preamble,
            thinking: ThinkingConfig::Off,
            fast: false,
            prompt: prompt.map(Box::new),
            resume: false,
        })
    }

    /// The model, level and speed `spec`, `thinking` and `fast` pick, fitted to the model as
    /// the session fits its own picks (S4).
    fn picked(&self, spec: &str, thinking: &str, fast: bool) -> Result<SessionModel, String> {
        let model = self.models.resolve(spec)?;
        let thinking = StoredThinking::parse_setting(thinking)
            .map(ThinkingConfig::from)
            .map_err(|error| error.to_string())?;
        let Reasoning { thinking, fast } = Reasoning::fitted(thinking, fast, &model);
        Ok(SessionModel {
            model,
            thinking,
            fast,
        })
    }

    /// The move `transition` names: a profile from the node's catalog, bound to the tools the
    /// session has, or a directory within the link's roots under the permissions the node
    /// keeps there. The session refuses a move it cannot take, as it does its front end's.
    fn transition_to(
        &self,
        transition: WireTransition,
        policy: Option<&PolicySource>,
    ) -> Result<Transition, String> {
        Ok(match transition {
            WireTransition::Profile { name } => {
                let profile = self
                    .prompt_profiles
                    .resolve(Some(&name))
                    .map_err(|error| error.to_string())?;
                if let Some(profile) = &profile {
                    profile
                        .tools()
                        .validate_bindings(self.registry.iter().iter().map(|entry| entry.name()))?;
                }
                Transition::Profile { name, profile }
            }
            WireTransition::Rebind { cwd } => {
                let cwd = self.cwd.join(cwd);
                if let Some(policy) = policy {
                    policy()
                        .connection
                        .admit_cwd(&cwd)
                        .map_err(|refused| refused.message)?;
                }
                let permissions =
                    try_load_permissions(&cwd).unwrap_or_else(|_| fail_closed_permissions());
                Transition::Rebind(Box::new(WorkspaceRebindTarget::Local { cwd, permissions }))
            }
        })
    }
}

/// `mention`, refused unless a session working in `cwd`, on the host or in a remote workspace
/// as `remote` says, reaches what it names.
fn reached(mention: Mention, cwd: &Path, remote: bool) -> Result<Mention, String> {
    let refused = |why: &str| Err(format!("{} {why}", mention.raw));
    match (&mention.target, remote) {
        (MentionTarget::Local(path), false) if cwd.join(path).exists() => Ok(mention),
        (MentionTarget::Local(_), false) => refused(NOT_ON_HOST),
        (MentionTarget::Local(_), true) => refused(LOCAL_ON_REMOTE),
        (MentionTarget::Remote(_), true) | (MentionTarget::Resource(_), _) => Ok(mention),
        (MentionTarget::Remote(_), false) => refused(REMOTE_ON_LOCAL),
    }
}

/// Loads the bytes of the prompt's `images` and of the images its `preamble` carries, as [`hold`]
/// loads each for `session`.
fn hold_all(
    images: &mut [ImageSource],
    preamble: &mut [Message],
    storage: &StateDir,
    session: SessionId,
) -> Result<(), String> {
    let media = MediaStore::new(storage);
    let preamble_images = preamble
        .iter_mut()
        .flat_map(|message| &mut message.content)
        .filter_map(|block| match block {
            ContentBlock::Image { source } => Some(source),
            _ => None,
        });
    let shown = |hash: &MediaHash| session_shows_file(storage, session, hash);
    images
        .iter_mut()
        .chain(preamble_images)
        .try_for_each(|image| hold(image, &media, shown))
}

/// Loads `image`'s bytes, unless it came with them, from the host's media store when it came as
/// a reference to a file the session already shows. A reference to any other file is refused.
fn hold(
    image: &mut ImageSource,
    media: &MediaStore,
    shown: impl Fn(&MediaHash) -> bool,
) -> Result<(), String> {
    let shown_here = image.stored().is_some_and(|stored| shown(&stored.sha256));
    if image.data().is_some() || (shown_here && image.load_from(media)) {
        return Ok(());
    }
    Err(IMAGE_NOT_HELD.to_owned())
}

/// The PDF `document` carries, refused without its bytes.
fn document(document: WireDocument) -> Result<DocumentSource, String> {
    let WireDocument {
        url,
        filename,
        page_count,
        data,
    } = document;
    let Some(data) = data else {
        return Err(format!(
            "{} {DOCUMENT_NOT_HELD}",
            filename.as_deref().unwrap_or(&url)
        ));
    };
    Ok(DocumentSource {
        url,
        filename,
        page_count,
        stored: None,
        data: Some(data.into()),
    })
}

/// The plan `plan` names for a session working in `cwd` under `state`, as the plan tool reads
/// the session's own: a plan file the session reads, or a plan the host keeps by reference.
fn hosted_plan(plan: PlanTarget, cwd: &Path, state: &StateDir) -> Result<PlanTarget, String> {
    match plan {
        PlanTarget::Local(path) => local_plan_path(&path, cwd, state)
            .map(PlanTarget::Local)
            .map_err(|_| format!("{} {PLAN_NOT_ON_HOST}", path.display())),
        reference @ PlanTarget::Remote(_) => Ok(reference),
    }
}

/// Resolves `resolve` off the caller's executor, as it reads the file system.
fn unblocked<T: Send + 'static>(
    resolve: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Resolving<T> {
    Box::pin(smol::unblock(resolve))
}

impl NodeIntents {
    /// Admits a session the link makes where this one works, answering the link's cap. The
    /// host's own controllers make sessions uncapped.
    fn admit_new(&self) -> Resolving<Option<PermissionMode>> {
        let Some(connection) = self.policy.as_ref().map(|policy| policy().connection) else {
            return Box::pin(future::ready(Ok(None)));
        };
        let cwd = self.session.cwd.clone();
        unblocked(move || {
            connection
                .admit_new(&cwd)
                .map(|()| Some(connection.max_permission_mode))
                .map_err(|refused| refused.message)
        })
    }
}

/// Refuses `intent` on a host whose front end runs no Lua.
fn without_lua<T: Send + 'static>(intent: &str) -> Resolving<T> {
    Box::pin(future::ready(Err(format!("{intent} {NO_HOST_LUA}"))))
}

impl HostIntents for NodeIntents {
    fn prompt(&self, prompt: WirePrompt) -> Resolving<AgentInput> {
        let session = Arc::clone(&self.session);
        unblocked(move || session.input(prompt))
    }

    fn selection(&self, spec: String, thinking: String, fast: bool) -> Resolving<SessionModel> {
        Box::pin(future::ready(self.session.picked(&spec, &thinking, fast)))
    }

    fn settings(&self) -> Resolving<SessionSettings> {
        let NodeSession {
            config,
            prompt_profiles,
            mcp,
            ..
        } = self.session.as_ref();
        Box::pin(future::ready(Ok(SessionSettings {
            config: config.clone(),
            prompt_profiles: Arc::clone(prompt_profiles),
            mcp: mcp.current(),
        })))
    }

    /// A move within a remote workspace resolves there, as the host's own `cd` resolves it.
    /// The link's roots name directories on the host, so they hold no move there.
    fn transition(&self, transition: WireTransition) -> Resolving<Transition> {
        match (transition, self.session.directories.clone()) {
            (WireTransition::Rebind { cwd }, Some(directories)) => Box::pin(async move {
                let (previous, change) = directories.resolve(&cwd.to_string_lossy()).await?;
                Ok(Transition::Rebind(Box::new(
                    WorkspaceRebindTarget::Remote {
                        previous,
                        change: Box::new(change),
                    },
                )))
            }),
            (transition, _) => {
                let (session, policy) = (Arc::clone(&self.session), self.policy.clone());
                unblocked(move || session.transition_to(transition, policy.as_ref()))
            }
        }
    }

    fn settings_change(
        &self,
        model: Option<String>,
        thinking: Option<String>,
    ) -> Resolving<SettingsChange> {
        let models = self.session.models.clone();
        Box::pin(async move { models.change(model, thinking).await })
    }

    fn admit_code(&self, action: &str) -> Result<(), String> {
        self.policy
            .as_ref()
            .map_or(Ok(()), |policy| policy().connection.admit_code(action))
    }

    fn plan(&self, plan: PlanTarget) -> Result<PlanTarget, String> {
        hosted_plan(plan, &self.session.cwd, &self.session.storage)
    }

    fn follow_mode(&self, mode: AgentMode) {
        self.session.mode.set(mode);
    }

    /// The fork is a session the link makes, so the link adopts it as it starts any other: only
    /// under the link limits' `allow_new_sessions`, in one of its roots, and no higher than its cap.
    fn adopt_fork(&self, mut fork: ForkedSession) -> Resolving<SessionId> {
        let Some(lua) = self.session.lua.clone() else {
            return without_lua(FORK_ADOPTION_INTENT);
        };
        let admitting = self.admit_new();
        Box::pin(async move {
            if let Some(cap) = admitting.await? {
                let mode = &mut fork.session.meta.permission_mode;
                *mode = Some(capped_mode(
                    mode.take().unwrap_or_else(|| cap.clone()),
                    &cap,
                ));
            }
            lua.adopt_fork(fork).await
        })
    }

    /// The fresh session is one the link makes, so the link starts it as it starts any other:
    /// only under the link limits' `allow_new_sessions`, in one of its roots, and no higher than its cap.
    /// It works where the session does.
    fn implement(&self, input: AgentInput, plan: PlanImplementation) -> Resolving<HostImplemented> {
        let Some(lua) = self.session.lua.clone() else {
            return without_lua(IMPLEMENT_INTENT);
        };
        let admitting = self.admit_new();
        let cwd = self.session.cwd.clone();
        Box::pin(async move {
            let max_permission_mode = admitting.await?;
            lua.implement(HostPlanHandoff {
                input,
                plan,
                cwd,
                max_permission_mode,
            })
            .await
        })
    }

    fn buffer_action(&self, buffer: Option<u64>, action: &str, row: usize) -> Resolving<bool> {
        let Some(lua) = &self.session.lua else {
            return without_lua(BUFFER_ACTION_INTENT);
        };
        let Some(buffer_id) = buffer.filter(|_| action == BUFFER_CLICK_ACTION) else {
            return Box::pin(future::ready(Ok(false)));
        };
        match self.admit_code(CLICK_BUFFER) {
            Ok(()) => lua.click(buffer_id, row),
            Err(refused) => Box::pin(future::ready(Err(refused))),
        }
    }

    fn set_private(&self, private: bool) -> Resolving<()> {
        Box::pin(self.session.privacy.clone().set(private))
    }

    fn private_sessions(&self) -> Resolving<HashSet<SessionId>> {
        let storage = self.session.storage.clone();
        unblocked(move || private_sessions(&storage).map_err(|error| error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::fs::Permissions;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use caudra_agent::mentions::{Mention, MentionTarget};
    use tempfile::TempDir;
    use test_case::test_case;

    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_storage::StateDir;
    use caudra_storage::plans::new_plan_path;
    use caudra_workspace::PlanRef;

    use caudra_agent::{ImageSource, Message, StoredSession};
    use caudra_providers::{ContentBlock, ImageMediaType, Role};
    use caudra_storage::id::SessionId;
    use caudra_storage::media::{MediaStore, StoredImage, StoredMedia};
    use caudra_storage::sessions::SessionDatabase;

    use super::{
        DOCUMENT_NOT_HELD, IMAGE_NOT_HELD, LOCAL_ON_REMOTE, NOT_ON_HOST, PLAN_NOT_ON_HOST,
        document, hold_all, hosted_plan, reached,
    };
    use crate::native::rpc::WireDocument;

    const HELD: &str = "held.rs";
    const MISSING: &str = "missing.rs";
    const DOCUMENT_URL: &str = "media://brief.pdf";
    const DOCUMENT_BYTES: &str = "JVBERi0xLjQ=";
    const PLAN_FILE: &str = "plan.md";
    const ELSEWHERE: &str = "/elsewhere/plan.md";
    const PLAN_REFERENCE: &str = "plan-test";
    const PRIVATE_DIRECTORY_MODE: u32 = 0o700;
    const MODEL: &str = "test/model";
    const PNG: &str = "image/png";
    const IMAGE_BYTES: &[u8] = b"held image";
    const IMAGE_BASE64: &str = "aGVsZCBpbWFnZQ==";

    enum Attached {
        Inline,
        ByReference,
    }

    enum Within {
        Prompt,
        Preamble,
    }

    fn mention(path: &str) -> Mention {
        Mention {
            raw: format!("@{path}"),
            target: MentionTarget::Local(path.into()),
            lines: None,
        }
    }

    #[test_case(HELD, false, None ; "a_file_the_host_has")]
    #[test_case(MISSING, false, Some(NOT_ON_HOST) ; "a_file_the_host_lacks")]
    #[test_case(HELD, true, Some(LOCAL_ON_REMOTE) ; "a_host_file_for_a_remote_workspace")]
    fn a_mention_reaches_only_what_the_session_works_in(
        path: &str,
        remote: bool,
        refused: Option<&str>,
    ) {
        let cwd = TempDir::new().unwrap();
        fs::write(cwd.path().join(HELD), "").unwrap();

        let answered = reached(mention(path), cwd.path(), remote);

        assert_eq!(
            answered,
            refused.map_or_else(|| Ok(mention(path)), |why| Err(format!("@{path} {why}")))
        );
    }

    /// A PDF runs with the bytes it came with, and one that came without them is refused by
    /// its name, or its address when it has none: the controller's media store means nothing
    /// on the host.
    #[test_case(Some(DOCUMENT_BYTES), None, Ok(DOCUMENT_BYTES.to_owned()) ; "with_its_bytes")]
    #[test_case(None, Some(HELD), Err(format!("{HELD} {DOCUMENT_NOT_HELD}")) ; "named_without_its_bytes")]
    #[test_case(None, None, Err(format!("{DOCUMENT_URL} {DOCUMENT_NOT_HELD}")) ; "unnamed_without_its_bytes")]
    fn a_document_runs_only_with_its_bytes(
        data: Option<&str>,
        filename: Option<&str>,
        expected: Result<String, String>,
    ) {
        let held = document(WireDocument {
            url: DOCUMENT_URL.into(),
            filename: filename.map(str::to_owned),
            page_count: 1,
            data: data.map(str::to_owned),
        });

        assert_eq!(held.map(|held| held.data.unwrap().to_string()), expected);
    }

    /// A plan resolves on the host as the plan tool resolves the session's own: one of the
    /// project's plans in the host's state, a file inside the session's working directory, or a
    /// plan kept by reference. A file anywhere else is refused by its path.
    #[cfg(unix)]
    #[test]
    fn a_plan_resolves_only_where_the_session_reads_plans() {
        let (cwd, state) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        fs::set_permissions(state.path(), Permissions::from_mode(PRIVATE_DIRECTORY_MODE)).unwrap();
        let state = StateDir::from_path(state.path().into());
        let owned = new_plan_path(&state, cwd.path()).unwrap();
        let inside = cwd.path().join(PLAN_FILE);
        let reference = PlanTarget::Remote(PlanRef::new(PLAN_REFERENCE).unwrap());

        let resolved = [
            hosted_plan(PlanTarget::Local(owned.clone()), cwd.path(), &state),
            hosted_plan(PlanTarget::Local(inside.clone()), cwd.path(), &state),
            hosted_plan(PlanTarget::Local(ELSEWHERE.into()), cwd.path(), &state),
            hosted_plan(reference.clone(), cwd.path(), &state),
        ];

        assert_eq!(
            resolved,
            [
                Ok(PlanTarget::Local(owned)),
                Ok(PlanTarget::Local(inside)),
                Err(format!("{ELSEWHERE} {PLAN_NOT_ON_HOST}")),
                Ok(reference),
            ]
        );
    }

    /// Saves a session that shows `shown` as an image of its unsent draft, when it names one.
    fn saved(database: &mut SessionDatabase, cwd: &str, shown: Option<&StoredMedia>) -> SessionId {
        let mut session = StoredSession::new(MODEL, cwd);
        session
            .meta
            .input_draft_images
            .extend(shown.map(|media| StoredImage::Media {
                media_type: PNG.into(),
                media: media.clone(),
            }));
        database.save(&session, None).unwrap();
        session.id
    }

    /// A controller's image runs with the bytes it came with, or as a reference to a file the
    /// session already shows. A reference to a file only another session shows is refused, in
    /// the prompt and in its preamble alike, so a controller that knows its hash gets no copy.
    #[cfg(unix)]
    #[test_case(Attached::Inline, Within::Prompt, false => Ok(()) ; "an_inline_upload")]
    #[test_case(Attached::ByReference, Within::Prompt, true => Ok(()) ; "a_file_the_session_shows")]
    #[test_case(Attached::ByReference, Within::Preamble, true => Ok(()) ; "a_file_the_session_shows_in_the_preamble")]
    #[test_case(Attached::ByReference, Within::Prompt, false => Err(IMAGE_NOT_HELD.to_owned()) ; "a_file_only_another_session_shows")]
    #[test_case(Attached::ByReference, Within::Preamble, false => Err(IMAGE_NOT_HELD.to_owned()) ; "a_file_only_another_session_shows_in_the_preamble")]
    fn an_image_by_reference_runs_only_when_the_session_already_shows_it(
        attached: Attached,
        within: Within,
        target_shows: bool,
    ) -> Result<(), String> {
        let root = TempDir::new().unwrap();
        fs::set_permissions(root.path(), Permissions::from_mode(PRIVATE_DIRECTORY_MODE)).unwrap();
        let state = StateDir::from_path(root.path().into());
        let cwd = root.path().to_str().unwrap();
        let media = MediaStore::new(&state).put(IMAGE_BYTES).unwrap();
        let mut database = SessionDatabase::open_state(&state).unwrap();
        saved(&mut database, cwd, Some(&media));
        let target = saved(&mut database, cwd, target_shows.then_some(&media));
        let image = match attached {
            Attached::Inline => ImageSource::new(ImageMediaType::Png, IMAGE_BASE64.into()),
            Attached::ByReference => ImageSource::try_from(StoredImage::Media {
                media_type: PNG.into(),
                media,
            })
            .unwrap(),
        };
        let (mut images, mut preamble) = match within {
            Within::Prompt => (vec![image], Vec::new()),
            Within::Preamble => (
                Vec::new(),
                vec![Message {
                    role: Role::User,
                    content: vec![ContentBlock::Image { source: image }],
                    ..Message::default()
                }],
            ),
        };

        hold_all(&mut images, &mut preamble, &state, target)?;

        let held = images.first().or_else(|| match &preamble[0].content[0] {
            ContentBlock::Image { source } => Some(source),
            _ => None,
        });
        assert_eq!(
            held.and_then(ImageSource::data).map(|data| &**data),
            Some(IMAGE_BASE64)
        );
        Ok(())
    }
}
