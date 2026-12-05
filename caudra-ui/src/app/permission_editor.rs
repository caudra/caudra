use arc_swap::ArcSwap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use caudra_agent::AgentMode;
use caudra_agent::permissions::editor::{
    GuardDraft, PermissionEditError, PermissionEditEvidence, PermissionEditOperation,
    PermissionEditPreview, PermissionEditSession, PermissionMatchPreview, PermissionPublication,
    PermissionRuleDraft, ResourceDraft, ResourcesDraft, SelectorDraft, SelectorValue,
    TemplateSource,
};
use caudra_agent::permissions::{
    ActivePolicyRule, PERMISSION_NOT_SAVED, PermissionAnswer, PermissionManager,
    PermissionProjectFilter, PermissionResourceAccess, PermissionResourceKind,
    PermissionRuleRecord, ReadOnlyVouch, VerifiedLocalSourceLocator,
};
use caudra_agent::session::control::{ControlError, ControlReply, SessionCommand, SessionControl};
use caudra_agent::session::persist::{PermissionMutationWriter, SessionWriter};
use caudra_agent::tools::ToolFilter;
use caudra_agent::types::Answerer;
use caudra_config::PermissionReviewCandidate;
use caudra_providers::Model;
use caudra_storage::StateDir;
use caudra_storage::id::{OperationId, SessionId, SessionRef};
use caudra_storage::permission_patterns::PatternDefinition;
use caudra_storage::permission_state::mutation::{
    PermissionCommitReceipt, PermissionMutationError, PermissionOwner, PermissionSnapshot,
    PreparedPermissionMutation,
};
use caudra_storage::sessions::SessionDatabase;
use caudra_workbench::Workbench;
use flume::{Receiver, TryRecvError};

use crate::components::Overlay;
use crate::components::permission_prompt::PermissionDecision;
use crate::components::permission_scope::editor::{EditorEvent, EditorLaunch, ScopeEditor};
use crate::components::permission_scope::model::ScopeModel;
use crate::components::permissions_picker::PermissionsPicker;
use crate::repaint::Dirty;
use crate::{AppSession, PermissionAuthorityBinding, PermissionAuthoritySession};

use super::App;
use super::session_tasks::{SessionTasks, TaskRuntime};
use super::workbench_styles;

const PERMISSION_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const PERMISSION_REFRESH_INTERVAL: Duration = Duration::from_secs(1);
pub(crate) const PERMISSION_WORKER_BUSY: &str =
    "A permission operation is still awaiting acknowledgment";
const PERMISSION_WORKER_GONE: &str = "Permission worker disconnected; inspect again before saving";
const PERMISSION_STALE: &str =
    "Permission context changed; draft retained. Reopen Permissions to revalidate";
const PERMISSION_SAVED: &str = "Permission change durably saved";
const PERMISSION_SUSPENDED: &str =
    "Permission draft suspended; reopen Permissions to resume and revalidate";
pub(super) const LOCAL_SOURCE_NOTICE: &str =
    "LOCAL policy source · Save changes text only; reload and fresh trust are separate";
const LOCAL_SOURCE_BUSY: &str =
    "Save or discard local source edits and wait for pending operations before returning";

pub(crate) struct SessionPermissionPublication {
    storage: StateDir,
    session: SessionId,
    writer: PermissionMutationWriter,
    snapshot: Arc<ArcSwap<PermissionSnapshot>>,
}

impl PermissionPublication for SessionPermissionPublication {
    fn snapshot(&self) -> Result<PermissionSnapshot, PermissionEditError> {
        let snapshot = SessionDatabase::open_read_only(&self.storage)
            .map_err(|error| PermissionEditError::Storage(error.to_string()))?
            .permission_snapshot(PermissionOwner::Conversation(self.session))?;
        self.snapshot.store(Arc::new(snapshot.clone()));
        Ok(snapshot)
    }

    fn commit(
        &self,
        prepared: &PreparedPermissionMutation,
    ) -> Result<PermissionCommitReceipt, PermissionEditError> {
        let reply = self.writer.submit(prepared.clone())?;
        match reply.recv_timeout(PERMISSION_WRITE_TIMEOUT) {
            Ok(result) => result.map_err(Into::into),
            Err(error) => {
                if let Some(receipt) = self.receipt(prepared.operation_id())? {
                    return Ok(receipt);
                }
                match reply.recv() {
                    Ok(result) => result.map_err(Into::into),
                    Err(_) => self.receipt(prepared.operation_id())?.ok_or_else(|| {
                        PermissionEditError::Storage(format!(
                            "Permission acknowledgment unavailable: {error}"
                        ))
                    }),
                }
            }
        }
    }

    fn receipt(
        &self,
        operation_id: OperationId,
    ) -> Result<Option<PermissionCommitReceipt>, PermissionEditError> {
        SessionDatabase::open_read_only(&self.storage)
            .map_err(|error| PermissionEditError::Storage(error.to_string()))?
            .permission_receipt(operation_id)
            .map_err(Into::into)
    }
}

/// Where a session stands with the durable conversation permission store.
///
/// A conversation grant is fenced against the session's own row, so the row
/// has to exist before anything can publish. A session that has nothing worth
/// keeping has no row, which is why publication waits for the first run rather
/// than happening at startup.
pub(crate) enum ConversationPermissions {
    /// Never publishes: tests, and any `App` built without durable storage.
    Detached,
    /// Durable, but the session is not on disk yet.
    Pending,
    Published(Arc<ArcSwap<PermissionSnapshot>>),
}

impl ConversationPermissions {
    pub(crate) fn published(&self) -> Option<&Arc<ArcSwap<PermissionSnapshot>>> {
        match self {
            Self::Published(snapshot) => Some(snapshot),
            Self::Detached | Self::Pending => None,
        }
    }

    pub(crate) fn is_published(&self) -> bool {
        self.published().is_some()
    }

    /// The state a session that owns no row yet starts in, keeping a
    /// non-durable `App` non-durable.
    pub(crate) fn deferred(&self) -> Self {
        match self {
            Self::Detached => Self::Detached,
            Self::Pending | Self::Published(_) => Self::Pending,
        }
    }
}

/// Who stores the row a session's conversation grants are fenced against.
pub(crate) enum GrantRow {
    /// The tab's own writer saves the session.
    Tab,
    /// The runtime that writes the session stores it. One it has not stored yet publishes at
    /// its first run, like a session with nothing to keep.
    Runtime,
}

pub(crate) fn attach_session_permissions(
    storage: &StateDir,
    writer: &Arc<SessionWriter>,
    row: GrantRow,
    session: &mut AppSession,
    manager: &Arc<PermissionManager>,
) -> Result<ConversationPermissions, String> {
    let started = Instant::now();
    let storage = storage.clone();
    let writer = Arc::clone(writer);
    let manager = Arc::clone(manager);
    let initial = Arc::new(session.clone());
    let clone_ms = started.elapsed().as_millis() as u64;
    let Some((snapshot, save_ms, read_ms, attach_ms)) = smol::block_on(smol::unblock(move || {
        let saving = Instant::now();
        let runtime_stores = matches!(row, GrantRow::Runtime);
        if !runtime_stores {
            writer
                .save_sync(Arc::clone(&initial))
                .map_err(|error| error.to_string())?;
        }
        let save_ms = saving.elapsed().as_millis() as u64;
        let reading = Instant::now();
        let current = SessionDatabase::open_read_only(&storage)
            .map_err(|error| error.to_string())?
            .permission_snapshot(PermissionOwner::Conversation(initial.id))
            .map_err(|error| error.to_string())?;
        let read_ms = reading.elapsed().as_millis() as u64;
        if runtime_stores && !current.revision.row_present {
            return Ok(None);
        }
        let attaching = Instant::now();
        let snapshot = Arc::new(ArcSwap::from_pointee(current));
        let publication = Arc::new(SessionPermissionPublication {
            storage,
            session: initial.id,
            writer: writer.permission_mutation_writer(),
            snapshot: Arc::clone(&snapshot),
        });
        manager
            .attach_permission_publication(publication)
            .map_err(|error| error.to_string())?;
        Ok::<_, String>(Some((
            snapshot,
            save_ms,
            read_ms,
            attaching.elapsed().as_millis() as u64,
        )))
    }))?
    else {
        tracing::info!(
            session_id = %session.id,
            total_ms = started.elapsed().as_millis() as u64,
            "session permissions wait for the runtime to store the session"
        );
        return Ok(ConversationPermissions::Pending);
    };
    let applying = Instant::now();
    snapshot
        .load()
        .apply_to_meta(session.id, &mut session.meta)
        .map_err(|error| error.to_string())?;
    tracing::info!(
        session_id = %session.id,
        clone_ms,
        save_ms,
        read_ms,
        attach_ms,
        apply_ms = applying.elapsed().as_millis() as u64,
        total_ms = started.elapsed().as_millis() as u64,
        "session permissions attached"
    );
    Ok(ConversationPermissions::Published(snapshot))
}

#[derive(Clone)]
struct EditIntent {
    operation: PermissionEditOperation,
    original: Option<Arc<PermissionRuleRecord>>,
    draft: Option<PermissionRuleDraft>,
}

impl EditIntent {
    fn begin(
        &self,
        manager: &PermissionManager,
    ) -> Result<PermissionEditSession, PermissionEditError> {
        let session = manager
            .begin_permission_edit(self.operation.clone(), PermissionEditEvidence::default())?;
        if self
            .original
            .as_deref()
            .is_some_and(|original| session.original() != Some(original))
        {
            return Err(PermissionEditError::Conflict);
        }
        Ok(session)
    }
}

struct ValidatedDraft {
    revision: u64,
    draft: PermissionRuleDraft,
    preview: Arc<PermissionEditPreview>,
}

#[derive(Clone)]
struct PermissionReplyGuard {
    owner: Weak<PermissionManager>,
    session: SessionId,
    context: (PathBuf, u64),
    revision: Option<u64>,
    epoch: u64,
}

struct PendingPermissionJob {
    guard: PermissionReplyGuard,
    reply: Receiver<Result<PermissionReply, PermissionEditError>>,
    mutation: bool,
}

struct PermissionInventory {
    records: Vec<PermissionRuleRecord>,
    candidates: Vec<PermissionReviewCandidate>,
    policy: Vec<ActivePolicyRule>,
    needs_trust: bool,
    trusted: bool,
    read_only_vouches: Vec<ReadOnlyVouch>,
}

impl PermissionInventory {
    fn load(manager: &PermissionManager) -> Result<Self, PermissionEditError> {
        Ok(Self {
            records: manager
                .structured_rule_inventory_filtered(&PermissionProjectFilter::All, true)
                .map_err(|error| PermissionEditError::Storage(error.to_string()))?,
            candidates: manager.review_candidates(),
            policy: manager.active_policy(),
            needs_trust: manager.needs_project_permission_config_trust(),
            trusted: manager.project_permission_config_trusted(),
            read_only_vouches: manager.read_only_vouches(),
        })
    }
}

enum PermissionReply {
    Rebound {
        authority: Box<PermissionAuthorityContext>,
        context: (PathBuf, u64),
        reply: Option<Result<Box<PermissionReply>, PermissionEditError>>,
    },
    Inventory(PermissionInventory),
    Begun {
        session: PermissionEditSession,
        intent: EditIntent,
        resume: bool,
    },
    Preview {
        session: PermissionEditSession,
        validated: ValidatedDraft,
    },
    Analyzed {
        revision: u64,
        target: usize,
        result: Result<PatternDefinition, PermissionEditError>,
        source: TemplateSource,
    },
    Saved(PermissionCommitReceipt),
    Answered {
        request: String,
        accepted: bool,
    },
    Refreshed(bool),
    Tested {
        revision: u64,
        test_revision: u64,
        result: Result<PermissionMatchPreview, String>,
    },
    Source(Box<Workbench>),
    CopyRequired(String),
}

fn permission_error_message(error: &PermissionEditError) -> String {
    match error {
        PermissionEditError::Invalid(fields) => fields
            .iter()
            .map(|field| format!("{:?}: {}", field.field, field.message))
            .collect::<Vec<_>>()
            .join("; "),
        _ => error.to_string(),
    }
}

#[derive(Clone)]
struct PermissionAuthorityContext {
    project: PathBuf,
    mode: AgentMode,
    model: String,
    session: PermissionAuthoritySession,
    binding: PermissionAuthorityBinding,
}

impl PermissionAuthorityContext {
    fn matches_runtime(
        &self,
        project: &Path,
        mode: &AgentMode,
        model: &Model,
        session: &PermissionAuthoritySession,
    ) -> bool {
        self.project.as_path() == project
            && self.mode == *mode
            && self.model == model.spec()
            && same_authority_session(&self.session, session)
    }

    fn matches(&self, other: &Self) -> bool {
        self.project == other.project
            && self.mode == other.mode
            && self.model == other.model
            && self.binding.registry_revision == other.binding.registry_revision
            && same_tool_filter(&self.binding.tool_filter, &other.binding.tool_filter)
            && same_authority_session(&self.session, &other.session)
    }
}

fn same_authority_session(
    left: &PermissionAuthoritySession,
    right: &PermissionAuthoritySession,
) -> bool {
    left.id == right.id && left.plan == right.plan
}

fn same_tool_filter(left: &ToolFilter, right: &ToolFilter) -> bool {
    match (left, right) {
        (ToolFilter::All, ToolFilter::All) => true,
        (ToolFilter::Only(left), ToolFilter::Only(right))
        | (ToolFilter::AllExcept(left), ToolFilter::AllExcept(right)) => left == right,
        (ToolFilter::ReadOnly(left), ToolFilter::ReadOnly(right))
        | (ToolFilter::Reads(left), ToolFilter::Reads(right)) => same_tool_filter(left, right),
        _ => false,
    }
}

#[derive(Default)]
pub(super) struct PermissionUi {
    pending: Option<PendingPermissionJob>,
    intent: Option<EditIntent>,
    session: Option<PermissionEditSession>,
    validated: Option<ValidatedDraft>,
    context: Option<(PathBuf, u64)>,
    suspended: Option<PermissionsPicker>,
    last_refresh: Option<Instant>,
    clock: Option<Instant>,
    epoch: u64,
    authority_context: Option<PermissionAuthorityContext>,
    editor_owner: Option<SessionId>,
    deferred_answer: Option<PermissionDecision>,
    pub(super) show_discovery: bool,
}

impl App {
    /// The first run is where a session earns its row: until then there is
    /// nothing on disk for a conversation grant to be fenced against. Rules
    /// granted while the publication waits are already persisted through
    /// `build_meta`, and the attach adopts them. A runtime that writes the
    /// session publishes them itself as it stores its first run, so its tab
    /// stays pending.
    pub(crate) fn publish_conversation_permissions(&mut self) -> Result<(), String> {
        if self.runtime_records_events()
            || !matches!(
                self.conversation_permissions,
                ConversationPermissions::Pending
            )
        {
            return Ok(());
        }
        let storage = self.storage.clone();
        let writer = Arc::clone(&self.storage_writer);
        let permissions = Arc::clone(&self.permissions);
        let row = GrantRow::Tab;
        self.conversation_permissions = attach_session_permissions(
            &storage,
            &writer,
            row,
            self.state.session_mut(),
            &permissions,
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn finish_permission_jobs(&mut self) {
        while let Some(pending) = &mut self.permission_ui.pending {
            let result = pending
                .reply
                .recv_timeout(PERMISSION_WRITE_TIMEOUT)
                .unwrap_or_else(|_| panic!("{PERMISSION_WORKER_GONE}"));
            let (sender, receiver) = flume::bounded(1);
            assert!(sender.send(result).is_ok());
            pending.reply = receiver;
            let _ = self.poll_permission_editor();
        }
    }

    pub(crate) fn sync_permission_authority(&mut self) -> Result<(), PermissionEditError> {
        let Some(factory) = &self.permission_authority_factory else {
            return Ok(());
        };
        let factory = Arc::clone(factory);
        let project = self.permissions.project_cwd();
        let mode = self.execution_agent_mode();
        let model = self.permission_authority_model();
        let model_spec = model.spec();
        let session = self.permission_authority_session();
        let profile = self
            .state
            .system_prompt_profile
            .as_ref()
            .map(|profile| profile.tools().clone())
            .unwrap_or_default();
        let context = match smol::block_on(smol::unblock(move || {
            let binding = factory(
                project.clone(),
                mode.clone(),
                model,
                profile,
                session.clone(),
            )?;
            Ok::<_, PermissionEditError>(PermissionAuthorityContext {
                project,
                mode,
                model: model_spec,
                session,
                binding,
            })
        })) {
            Ok(context) => context,
            Err(error) => {
                self.invalidate_permission_authority();
                return Err(error);
            }
        };
        if self
            .permission_ui
            .authority_context
            .as_ref()
            .is_some_and(|previous| previous.matches(&context))
        {
            return Ok(());
        }
        self.permissions
            .set_permission_authority_provider(Arc::clone(&context.binding.provider));
        self.permission_ui.authority_context = Some(context);
        self.suspend_permission_editor();
        self.permission_ui.context = Some(self.permissions.pattern_candidate_context());
        self.sync_pattern_discovery_context();
        Ok(())
    }

    fn permission_authority_session(&self) -> PermissionAuthoritySession {
        PermissionAuthoritySession {
            id: SessionRef::from(self.state.session.id),
            plan: self.state.plan.target(),
        }
    }

    fn permission_authority_model(&self) -> Model {
        self.effective_model_slot
            .as_ref()
            .map(|slot| slot.load().model.clone())
            .unwrap_or_else(|| self.state.model.clone())
    }

    fn refresh_permission_runtime_context(&mut self) {
        if self
            .permission_ui
            .authority_context
            .as_ref()
            .is_some_and(|context| {
                !context.matches_runtime(
                    &self.permissions.project_cwd(),
                    &self.execution_agent_mode(),
                    &self.permission_authority_model(),
                    &self.permission_authority_session(),
                )
            })
        {
            self.invalidate_permission_authority();
        }
    }

    pub(crate) fn invalidate_permission_authority(&mut self) {
        if let Some(context) = self.permission_ui.authority_context.take() {
            self.permissions
                .set_permission_authority_provider(context.binding.provider);
        }
        self.suspend_permission_editor();
    }

    pub(super) fn open_permission_source(&mut self, locator: VerifiedLocalSourceLocator) {
        if self.parked_workbench.is_some() {
            self.flash(LOCAL_SOURCE_BUSY.into());
            return;
        }
        let styles = workbench_styles();
        self.permission_job(None, false, move |manager| {
            let verified_origin = || {
                manager
                    .active_policy()
                    .iter()
                    .any(|policy| policy.verified_local_source_locator.as_ref() == Some(&locator))
            };
            if !verified_origin() {
                return Err(PermissionEditError::Conflict);
            }
            let workbench = Workbench::open_local_source(
                styles,
                locator.path(),
                None,
                &locator,
                |path, bytes, expected| {
                    expected
                        .verify_loaded_bytes(path, bytes)
                        .map_err(|error| error.to_string())
                },
            )
            .map_err(|error| PermissionEditError::Unavailable(error.to_string()))?;
            if !verified_origin() {
                return Err(PermissionEditError::Conflict);
            }
            Ok(PermissionReply::Source(Box::new(workbench)))
        });
    }

    pub(super) fn close_permission_source(&mut self) {
        if self.parked_workbench.is_some() && self.workbench.blocks_workspace_change() {
            self.flash(LOCAL_SOURCE_BUSY.into());
            return;
        }
        self.workbench.close();
        if let Some(parked) = self.parked_workbench.take() {
            self.workbench = parked;
            self.workbench.set_styles(workbench_styles());
            self.flash(LOCAL_SOURCE_NOTICE.into());
        }
    }

    fn permission_job(
        &mut self,
        revision: Option<u64>,
        mutation: bool,
        work: impl FnOnce(Arc<PermissionManager>) -> Result<PermissionReply, PermissionEditError>
        + Send
        + 'static,
    ) -> bool {
        self.permission_job_for(Arc::clone(&self.permissions), revision, mutation, work)
    }

    fn permission_job_for(
        &mut self,
        manager: Arc<PermissionManager>,
        revision: Option<u64>,
        mutation: bool,
        work: impl FnOnce(Arc<PermissionManager>) -> Result<PermissionReply, PermissionEditError>
        + Send
        + 'static,
    ) -> bool {
        if self.permission_ui.pending.is_some() {
            self.flash(PERMISSION_WORKER_BUSY.into());
            return false;
        }
        let guard = PermissionReplyGuard {
            owner: Arc::downgrade(&manager),
            session: self.state.session.id,
            context: manager.pattern_candidate_context(),
            revision,
            epoch: self.permission_ui.epoch,
        };
        let (sender, reply) = flume::bounded(1);
        smol::spawn(async move {
            let result = smol::unblock(move || work(manager)).await;
            let _ = sender.send(result);
        })
        .detach();
        self.permission_ui.pending = Some(PendingPermissionJob {
            guard,
            reply,
            mutation,
        });
        true
    }

    fn permission_editor_job(
        &mut self,
        revision: Option<u64>,
        mutation: bool,
        work: impl FnOnce(Arc<PermissionManager>) -> Result<PermissionReply, PermissionEditError>
        + Send
        + 'static,
    ) -> bool {
        let factory = self.permission_authority_factory.clone();
        let previous = self.permission_ui.authority_context.clone();
        let project = self.permissions.project_cwd();
        let mode = self.execution_agent_mode();
        let model = self.permission_authority_model();
        let session = self.permission_authority_session();
        let profile = self
            .state
            .system_prompt_profile
            .as_ref()
            .map(|profile| profile.tools().clone())
            .unwrap_or_default();
        self.permission_job(revision, mutation, move |manager| {
            if let Some(factory) = factory {
                let model_spec = model.spec();
                let binding = factory(
                    project.clone(),
                    mode.clone(),
                    model,
                    profile,
                    session.clone(),
                )?;
                let authority = PermissionAuthorityContext {
                    project,
                    mode,
                    model: model_spec,
                    session,
                    binding,
                };
                if previous
                    .as_ref()
                    .is_none_or(|previous| !previous.matches(&authority))
                {
                    manager
                        .set_permission_authority_provider(Arc::clone(&authority.binding.provider));
                    let context = manager.pattern_candidate_context();
                    let reply = revision.is_none().then(|| work(manager).map(Box::new));
                    return Ok(PermissionReply::Rebound {
                        authority: Box::new(authority),
                        context,
                        reply,
                    });
                }
            }
            work(manager)
        })
    }

    fn permission_template_job(
        &mut self,
        revision: u64,
        target: usize,
        source: TemplateSource,
        analyze: impl FnOnce(
            &PermissionManager,
            &PermissionEditSession,
            &TemplateSource,
        ) -> Result<PatternDefinition, PermissionEditError>
        + Send
        + 'static,
    ) {
        if self.permission_ui.editor_owner != Some(self.state.session.id) {
            self.permission_failure(PERMISSION_STALE);
            return;
        }
        let Some(editor) = self.permissions_picker.editor_mut() else {
            return;
        };
        if editor.revision() != revision || editor.is_suspended() || editor.is_editing() {
            return;
        }
        let Some(session) = self.permission_ui.session.clone() else {
            editor.analysis_failed(revision, PERMISSION_STALE);
            return;
        };
        self.permission_ui.validated = None;
        if !self.permission_editor_job(Some(revision), false, move |manager| {
            let result = analyze(&manager, &session, &source);
            Ok(PermissionReply::Analyzed {
                revision,
                target,
                result,
                source,
            })
        }) && let Some(editor) = self.permissions_picker.editor_mut()
        {
            editor.analysis_failed(revision, PERMISSION_WORKER_BUSY);
        }
    }

    pub(super) fn request_permission_inventory(&mut self) {
        if self.permission_ui.pending.is_some() {
            self.flash(PERMISSION_WORKER_BUSY.into());
            return;
        }
        self.refresh_permission_runtime_context();
        self.sync_pattern_discovery_context();
        if let Some(picker) = self.permission_ui.suspended.take() {
            self.permissions_picker = picker;
            if let Some(editor) = self.permissions_picker.editor_mut() {
                editor.set_visible(true);
            }
            if let Some(intent) = self.permission_ui.intent.clone() {
                self.permission_editor_job(None, false, move |manager| {
                    Ok(PermissionReply::Begun {
                        session: intent.begin(&manager)?,
                        intent,
                        resume: true,
                    })
                });
            }
            return;
        }
        self.permission_job(None, false, |manager| {
            PermissionInventory::load(&manager).map(PermissionReply::Inventory)
        });
    }

    pub(super) fn handle_permission_editor(&mut self, event: EditorEvent) {
        self.refresh_permission_runtime_context();
        match event {
            EditorEvent::Begin(launch) => {
                let (operation, original, draft) = match launch {
                    EditorLaunch::New => (PermissionEditOperation::Create, None, None),
                    EditorLaunch::Edit(record) => (
                        PermissionEditOperation::Replace(record.id.clone()),
                        Some(record),
                        None,
                    ),
                    EditorLaunch::Duplicate(record) => (
                        PermissionEditOperation::Duplicate(record.id.clone()),
                        Some(record),
                        None,
                    ),
                    EditorLaunch::Copy { source, draft } => (
                        PermissionEditOperation::Copy(source.id.clone()),
                        Some(source),
                        draft.map(|draft| *draft),
                    ),
                    EditorLaunch::Discover(candidate) => {
                        let mut draft = PermissionRuleDraft::blank();
                        draft.resources = ResourcesDraft::Constrained(vec![ResourceDraft {
                            original_index: None,
                            kind: PermissionResourceKind::Command,
                            selector: SelectorDraft::Replace(SelectorValue::CommandTemplate {
                                definition: Box::new(candidate.definition.clone()),
                                source: None,
                            }),
                            access: GuardDraft::Equals(PermissionResourceAccess::Execute),
                            protected: GuardDraft::Equals(false),
                            attributes: Default::default(),
                        }]);
                        (
                            PermissionEditOperation::ActivateDiscovery,
                            None,
                            Some(draft),
                        )
                    }
                };
                self.begin_permission_intent(EditIntent {
                    operation,
                    original,
                    draft,
                });
            }
            EditorEvent::Preview { revision, draft } => {
                if self.permission_ui.editor_owner != Some(self.state.session.id) {
                    self.permission_failure("This draft belongs to a different conversation; cancel it and explicitly create or copy a rule here");
                    return;
                }
                let Some(intent) = self.permission_ui.intent.clone() else {
                    return;
                };
                let Some(editor) = self.permissions_picker.editor_mut() else {
                    return;
                };
                if revision != editor.revision()
                    || editor.is_suspended()
                    || &*draft != editor.draft()
                {
                    return;
                }
                self.permission_ui.validated = None;
                let session = self.permission_ui.session.clone();
                self.permission_editor_job(Some(revision), false, move |manager| {
                    let session = match session {
                        Some(session) => session,
                        None => intent.begin(&manager)?,
                    };
                    let preview = match manager.preview_permission_edit(&session, &draft) {
                        Ok(preview) => Arc::new(preview),
                        Err(PermissionEditError::Unavailable(reason))
                            if reason == PermissionMutationError::DifferentDatabase.to_string() =>
                        {
                            return Ok(PermissionReply::CopyRequired(reason));
                        }
                        Err(error) => return Err(error),
                    };
                    Ok(PermissionReply::Preview {
                        session,
                        validated: ValidatedDraft {
                            revision,
                            draft: *draft,
                            preview,
                        },
                    })
                });
            }
            EditorEvent::Analyze {
                revision,
                target,
                authority_key,
                source,
                proposed,
            } => {
                self.permission_template_job(
                    revision,
                    target,
                    source,
                    move |manager, session, source| {
                        manager.analyze_permission_template(
                            session,
                            &authority_key,
                            source,
                            &proposed,
                        )
                    },
                );
            }
            EditorEvent::Seed {
                revision,
                target,
                authority_key,
                source,
                name,
            } => {
                self.permission_template_job(
                    revision,
                    target,
                    source,
                    move |manager, session, source| {
                        manager.seed_permission_template(session, &authority_key, source, &name)
                    },
                );
            }
            EditorEvent::Test {
                revision,
                test_revision,
                example,
            } => {
                let Some(editor) = self.permissions_picker.editor_mut() else {
                    return;
                };
                let Some(validated) = &self.permission_ui.validated else {
                    editor.receive_test(
                        revision,
                        test_revision,
                        Err("Preview the current draft before testing".into()),
                    );
                    return;
                };
                if editor.revision() != revision
                    || editor.is_suspended()
                    || validated.revision != revision
                    || editor.draft() != &validated.draft
                {
                    return;
                }
                let preview = Arc::clone(&validated.preview);
                self.permission_editor_job(Some(revision), false, move |manager| {
                    let result = manager
                        .preview_permission_example(
                            &preview,
                            &example.authority_key,
                            &example.input,
                        )
                        .map_err(|error| error.to_string());
                    Ok(PermissionReply::Tested {
                        revision,
                        test_revision,
                        result,
                    })
                });
            }
            EditorEvent::Save {
                revision,
                acknowledged,
            } => {
                let Some(editor) = self.permissions_picker.editor_mut() else {
                    return;
                };
                let Some(validated) = &self.permission_ui.validated else {
                    self.permission_failure("Validate and review the current draft before saving");
                    return;
                };
                if revision != editor.revision()
                    || editor.is_suspended()
                    || revision != validated.revision
                    || editor.draft() != &validated.draft
                    || editor.is_editing()
                {
                    self.permission_failure("The draft changed; preview and review again");
                    return;
                }
                let confirmation = match validated.preview.confirm(&acknowledged) {
                    Ok(confirmation) => confirmation,
                    Err(error) => {
                        self.permission_failure(&error.to_string());
                        return;
                    }
                };
                let preview = Arc::clone(&validated.preview);
                let draft = validated.draft.clone();
                self.permission_editor_job(Some(revision), true, move |manager| {
                    let receipt =
                        match manager.commit_permission_edit(&preview, &confirmation, &draft) {
                            Ok(receipt) => receipt,
                            Err(error) => {
                                manager.permission_edit_receipt(&preview)?.ok_or(error)?
                            }
                        };
                    manager
                        .refresh_permission_state()
                        .map_err(|error| PermissionEditError::Storage(error.to_string()))?;
                    Ok(PermissionReply::Saved(receipt))
                });
            }
            EditorEvent::Cancel => {
                if self
                    .permission_ui
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.mutation)
                {
                    self.flash(PERMISSION_WORKER_BUSY.into());
                    return;
                }
                self.permissions_picker.close_editor();
                self.permission_ui.epoch = self.permission_ui.epoch.saturating_add(1);
                self.permission_ui.session = None;
                self.permission_ui.intent = None;
                self.permission_ui.validated = None;
            }
            EditorEvent::Copy(text) => self.copy_to_clipboard(&text),
        }
    }

    fn begin_permission_intent(&mut self, intent: EditIntent) {
        if self
            .permissions_picker
            .editor_mut()
            .is_some_and(|editor| editor.is_dirty())
            && !matches!(intent.operation, PermissionEditOperation::Copy(_))
        {
            self.flash(
                "Save or cancel the current draft before starting another permission edit".into(),
            );
            return;
        }
        self.permission_editor_job(None, false, move |manager| {
            Ok(PermissionReply::Begun {
                session: intent.begin(&manager)?,
                intent,
                resume: false,
            })
        });
    }

    pub(super) fn request_permission_revoke(&mut self, id: String) {
        self.begin_permission_intent(EditIntent {
            operation: PermissionEditOperation::Revoke(id),
            original: None,
            draft: None,
        });
    }

    pub(super) fn request_permission_answer(&mut self, decision: PermissionDecision) {
        if self
            .task_interactions
            .permissions
            .get(&decision.request_id)
            .is_some_and(|origin| !self.task_response_current(origin))
        {
            self.resolve_permission_prompt(&decision.request_id);
            return;
        }
        let manager = self.permissions.clone();
        let elsewhere = self
            .session_runtime
            .clone()
            .filter(|_| !self.runtime_in_process);
        if elsewhere.is_none() && self.session_pending_request(&decision.request_id).is_none() {
            self.resolve_permission_prompt(&decision.request_id);
            return;
        }
        if self.permission_ui.pending.is_some() {
            if self.permission_ui.deferred_answer.is_none() {
                self.permission_ui.deferred_answer = Some(decision);
            }
            return;
        }
        let task = self
            .task_interactions
            .permissions
            .get(&decision.request_id)
            .cloned();
        let runtime = self.session_tasks().map(SessionTasks::held);
        self.permission_job_for(manager, None, true, move |manager| {
            if let Some(origin) = task
                && !super::tasks::task_response_current(
                    runtime.as_ref().map(TaskRuntime::view),
                    &origin,
                )
            {
                return Ok(PermissionReply::Answered {
                    request: decision.request_id,
                    accepted: true,
                });
            }
            let transient = matches!(
                decision.answer,
                PermissionAnswer::AllowOnce
                    | PermissionAnswer::Deny
                    | PermissionAnswer::DenyWithGuidance(_)
            );
            let request_id = decision.request_id.clone();
            let accepted = match elsewhere {
                Some(runtime) => answer_elsewhere(runtime.as_ref(), request_id, decision.answer)
                    .unwrap_or(transient),
                None => {
                    manager.answer(&request_id, decision.answer)
                        || transient
                        || manager.pending_request(&request_id).is_none()
                }
            };
            Ok(PermissionReply::Answered {
                request: decision.request_id,
                accepted,
            })
        });
    }

    /// Closes the prompt the reader answered, and with it the wait the call's
    /// title names. The prompt does not record which chat asked, and a chat
    /// without the call has nothing to settle.
    fn resolve_permission_prompt(&mut self, request_id: &str) {
        self.task_interactions.permissions.remove(request_id);
        if !self.permission_prompt.resolve(request_id) {
            return;
        }
        for chat in &mut self.chats {
            chat.approval_settled(request_id);
        }
    }

    fn permission_failure(&mut self, message: &str) {
        self.permission_ui.validated = None;
        if let Some(editor) = self.permissions_picker.editor_mut() {
            editor.save_failed(message);
        }
        self.flash(message.into());
    }

    pub(super) fn suspend_permission_editor(&mut self) {
        self.permission_ui.epoch = self.permission_ui.epoch.saturating_add(1);
        if self.permissions_picker.editor_mut().is_some() {
            if let Some(editor) = self.permissions_picker.editor_mut() {
                editor.suspend();
            }
            self.permission_ui.validated = None;
            self.permission_ui.session = None;
            self.permission_ui.suspended = Some(std::mem::replace(
                &mut self.permissions_picker,
                PermissionsPicker::new(),
            ));
            self.flash(PERMISSION_SUSPENDED.into());
        } else {
            self.permissions_picker.close();
        }
    }

    pub(crate) fn permission_job_pending(&self) -> bool {
        self.permission_ui.pending.is_some()
    }

    pub(crate) fn permission_mutation_pending(&self) -> bool {
        self.permission_ui
            .pending
            .as_ref()
            .is_some_and(|pending| pending.mutation)
    }

    pub(crate) fn workbench_blocks_workspace_change(&self) -> bool {
        self.parked_workbench.is_some() || self.workbench.blocks_workspace_change()
    }

    pub(super) fn poll_permission_editor(&mut self) -> Dirty {
        self.refresh_permission_runtime_context();
        let context = self.permissions.pattern_candidate_context();
        if self.permission_ui.pending.is_none()
            && self
                .permission_ui
                .context
                .as_ref()
                .is_some_and(|previous| previous != &context)
        {
            self.suspend_permission_editor();
            self.sync_pattern_discovery_context();
        }
        let Some(pending) = &self.permission_ui.pending else {
            self.permission_ui.context = Some(context.clone());
            if let Some(decision) = self.permission_ui.deferred_answer.take() {
                self.request_permission_answer(decision);
                return Dirty::YES;
            }
            let elapsed = self
                .permission_ui
                .clock
                .get_or_insert_with(Instant::now)
                .elapsed();
            if self.permissions_picker.is_open()
                && let Some(event) = self
                    .permissions_picker
                    .editor_mut()
                    .and_then(|editor| editor.poll_preview(elapsed))
            {
                self.handle_permission_editor(event);
                return Dirty::YES;
            }
            if self
                .permission_ui
                .last_refresh
                .is_none_or(|last| last.elapsed() >= PERMISSION_REFRESH_INTERVAL)
            {
                self.permission_ui.last_refresh = Some(Instant::now());
                self.permission_editor_job(None, false, |manager| {
                    manager
                        .poll_permission_changes()
                        .map(PermissionReply::Refreshed)
                        .map_err(|error| PermissionEditError::Storage(error.to_string()))
                });
            }
            return Dirty::NO;
        };
        let result = match pending.reply.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return Dirty::NO,
            Err(TryRecvError::Disconnected) => Err(PermissionEditError::Unavailable(
                PERMISSION_WORKER_GONE.into(),
            )),
        };
        let Some(pending) = self.permission_ui.pending.take() else {
            return Dirty::NO;
        };
        if let Ok(PermissionReply::Answered { request, .. }) = &result
            && !pending
                .guard
                .owner
                .ptr_eq(&Arc::downgrade(&self.permissions))
        {
            self.resolve_permission_prompt(request);
            return Dirty::YES;
        }
        let valid_authority = match &result {
            Ok(PermissionReply::Rebound {
                authority,
                context: published,
                ..
            }) => {
                *published == context
                    && authority.matches_runtime(
                        &self.permissions.project_cwd(),
                        &self.execution_agent_mode(),
                        &self.permission_authority_model(),
                        &self.permission_authority_session(),
                    )
            }
            _ => pending.guard.context == context,
        };
        let valid_context = pending.guard.session == self.state.session.id
            && pending
                .guard
                .owner
                .ptr_eq(&Arc::downgrade(&self.permissions))
            && valid_authority;
        if valid_context && let Ok(PermissionReply::Rebound { authority, .. }) = &result {
            self.permission_ui.authority_context = Some(authority.as_ref().clone());
        }
        let valid_epoch = pending.mutation || pending.guard.epoch == self.permission_ui.epoch;
        let valid_revision = pending.guard.revision.is_none_or(|revision| {
            self.permissions_picker
                .editor_mut()
                .is_some_and(|editor| !editor.is_suspended() && editor.revision() == revision)
        });
        if !valid_context || !valid_revision || !valid_epoch {
            if pending.guard.context != context {
                self.suspend_permission_editor();
                self.sync_pattern_discovery_context();
                self.permission_ui.context = Some(context);
            }
            if pending.mutation {
                self.flash(match result {
                    Ok(PermissionReply::Saved(_)) => "Previously reviewed permission was saved; the current draft needs fresh review".into(),
                    _ => PERMISSION_STALE.into(),
                });
            }
            return Dirty::YES;
        }
        self.permission_ui.context = Some(context.clone());
        let mut rebound = false;
        let result = match result {
            Ok(PermissionReply::Rebound {
                authority, reply, ..
            }) => {
                self.permission_ui.authority_context = Some(*authority);
                self.suspend_permission_editor();
                self.sync_pattern_discovery_context();
                rebound = true;
                match reply {
                    Some(reply) => {
                        if matches!(&reply, Ok(reply) if matches!(reply.as_ref(), PermissionReply::Begun { resume: true, .. }))
                            && let Some(picker) = self.permission_ui.suspended.take()
                        {
                            self.permissions_picker = picker;
                        }
                        reply.map(|reply| *reply)
                    }
                    None => {
                        self.flash(PERMISSION_STALE.into());
                        return Dirty::YES;
                    }
                }
            }
            result => result,
        };
        match result {
            Ok(PermissionReply::Rebound { .. }) => self.permission_failure(PERMISSION_STALE),
            Err(error) => {
                let message = permission_error_message(&error);
                self.permission_failure(&message);
            }
            Ok(PermissionReply::Inventory(inventory)) => {
                self.permissions_picker.set_current_project(Some(context.0));
                self.permissions_picker.open(
                    inventory.records,
                    &inventory.candidates,
                    &inventory.policy,
                    inventory.needs_trust,
                    inventory.trusted,
                    &inventory.read_only_vouches,
                );
                self.refresh_permission_suggestions();
                if self.permission_ui.show_discovery {
                    self.permissions_picker.show_discovery();
                    self.permission_ui.show_discovery = false;
                }
            }
            Ok(PermissionReply::Begun {
                session,
                intent,
                resume,
            }) => {
                self.permissions_picker.set_current_project(Some(context.0));
                if resume {
                    if let Some(editor) = self.permissions_picker.editor_mut() {
                        editor.resume(session.catalog().clone());
                    }
                } else {
                    self.permission_ui.suspended = None;
                    let editor = match &intent.draft {
                        Some(draft) => ScopeEditor::new(
                            draft.clone(),
                            session.catalog().clone(),
                            session
                                .original()
                                .map(|record| ScopeModel::record(Arc::new(record.clone()))),
                        ),
                        None => ScopeEditor::from_session(&session),
                    };
                    self.permissions_picker.set_editor(editor);
                    self.permission_ui.editor_owner = Some(self.state.session.id);
                }
                self.permission_ui.session = Some(session);
                self.permission_ui.intent = Some(intent);
                self.permission_ui.validated = None;
                self.flash(format!("Editor ready · {} pending requests may be released by a saved grant; samples are never executed", self.permissions.pending_count()));
            }
            Ok(PermissionReply::Preview { session, validated }) => {
                if let Some(editor) = self.permissions_picker.editor_mut() {
                    editor.receive_backend_preview(validated.revision, &validated.preview);
                }
                self.permission_ui.session = Some(session);
                self.permission_ui.validated = Some(validated);
            }
            Ok(PermissionReply::Analyzed {
                revision,
                target,
                result,
                source,
            }) => match result {
                Ok(definition) => {
                    if let Some(editor) = self.permissions_picker.editor_mut() {
                        editor.set_analyzed_template(revision, target, definition, source);
                    }
                }
                Err(error) => {
                    let message = permission_error_message(&error);
                    if let Some(editor) = self.permissions_picker.editor_mut() {
                        editor.analysis_failed(revision, &message);
                    }
                    self.flash(message);
                }
            },
            Ok(PermissionReply::Tested {
                revision,
                test_revision,
                result,
            }) => {
                if let Some(editor) = self.permissions_picker.editor_mut() {
                    editor.receive_test(revision, test_revision, result);
                }
            }
            Ok(PermissionReply::Source(workbench)) => {
                if self.parked_workbench.is_none() {
                    self.permissions_picker.close();
                    self.parked_workbench =
                        Some(std::mem::replace(&mut self.workbench, *workbench));
                    self.flash(LOCAL_SOURCE_NOTICE.into());
                }
            }
            Ok(PermissionReply::CopyRequired(reason)) => {
                self.permission_ui.validated = None;
                if let Some(editor) = self.permissions_picker.editor_mut() {
                    editor.offer_copy(&reason);
                }
            }
            Ok(PermissionReply::Saved(_receipt)) => {
                self.permissions_picker.close_editor();
                self.permission_ui.session = None;
                self.permission_ui.intent = None;
                self.permission_ui.validated = None;
                self.permission_ui.editor_owner = None;
                self.request_permission_inventory();
                self.flash(PERMISSION_SAVED.into());
            }
            Ok(PermissionReply::Answered { request, accepted }) => {
                if accepted {
                    self.resolve_permission_prompt(&request);
                } else {
                    self.flash(PERMISSION_NOT_SAVED.into());
                }
            }
            Ok(PermissionReply::Refreshed(changed)) => {
                if !changed {
                    return Dirty::from(rebound);
                }
                if self.permissions_picker.editor_mut().is_some() {
                    self.suspend_permission_editor();
                } else if self.permissions_picker.is_open() {
                    self.request_permission_inventory();
                }
            }
        }
        Dirty::YES
    }
}

/// Answers a permission request of a runtime in another process, waiting for it to say whether
/// it took the answer: true too when the request no longer waits, as the tab's own manager
/// counts it.
fn answer_elsewhere(
    runtime: &dyn SessionControl,
    request_id: String,
    answer: PermissionAnswer,
) -> Result<bool, ControlError> {
    let (reply, answered) = ControlReply::channel();
    runtime.request(
        SessionCommand::PermissionAnswer {
            request_id,
            answer,
            by: Answerer::User,
            reply,
        }
        .into(),
    )?;
    answered
        .recv()
        .unwrap_or(Err(ControlError::Closed))
        .map(|_| true)
}

#[cfg(test)]
pub(super) mod tests {
    use std::borrow::Cow;
    use std::collections::BTreeSet;

    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread;

    use arc_swap::ArcSwap;

    use caudra_agent::AgentMode;
    use caudra_agent::permissions::editor::{
        ArgumentMode, ArgumentsDraft, AuthorityCatalog, EditableAuthorityDescriptor, IdentityDraft,
        PermissionAuthorityLease, PermissionAuthorityProvider, PermissionEditError,
        PermissionExampleAnalysis, PermissionPublication, PermissionRuleDraft, ProjectDraft,
        ResourceCapability, SelectorMode, TemplateAnalysis, TemplateSource,
    };
    use caudra_agent::permissions::{
        PermissionLifetime, PermissionManager, PermissionResourceAccess, PermissionResourceKind,
        PermissionResourceSelector, StructuredPermissionEffect,
    };
    use caudra_agent::tools::native::plan::PlanTarget;
    use caudra_agent::tools::registry::{
        ParseError, RegisteredTool, Tool, ToolEffect, ToolInvocation, ToolSource, TrustedToolSource,
    };
    use caudra_agent::tools::{DescriptionContext, ToolFilter};
    use caudra_config::PermissionsConfig;
    use caudra_storage::id::{OperationId as PermissionOperationId, SessionRef};
    use caudra_storage::permission_patterns::{ArgumentRole, PatternToken, SlotCombinations};
    use caudra_storage::permission_state::mutation::{
        PermissionCommitReceipt, PermissionOwner, PermissionSnapshot, PreparedPermissionMutation,
    };
    use caudra_storage::sessions::SessionDatabase;
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use serde_json::{Value, json};

    use test_case::test_case;
    use unicode_width::UnicodeWidthStr;

    use crate::PermissionAuthorityBinding;
    use crate::app::mode::{Mode, PlanState};
    use crate::app::tests::{pattern_suggestion_candidate, test_app};
    use crate::components::buffer_text;
    use crate::components::permission_prompt::{assert_plain, buffer_rows};
    use crate::components::permission_scope::editor::{
        EditorEvent, EditorLaunch, EditorTestExample, ScopeEditor,
    };
    use crate::components::permissions_picker::PermissionsPickerAction;

    use super::{
        App, ConversationPermissions, GuardDraft, PERMISSION_SAVED, PermissionReply, PermissionUi,
        ResourceDraft, ResourcesDraft, SelectorDraft, SelectorValue, SessionPermissionPublication,
    };

    const TOOL: &str = "editor-test-shell";
    const PLAN_FILE: &str = "plan.md";
    const OWNER: &str = "workcell";
    const CONTRACT: &str = "shell.execution.v1";
    const COMMAND: &str = "git show *";
    const LABEL: &str = "Explicitly reviewed rule";
    const NEXT_LABEL: &str = "Changed display label";
    const NEVER_EXECUTE: &str = "The permission editor must never invoke a tool";
    const WRITE_FAILED: &str = "injected permission writer failure";
    const EXAMPLE_UNAVAILABLE: &str = "example recorded without executing";
    const REGISTRY_REVISION: u64 = 1;
    const SEED_COMMAND: &str = "git show 'two words' ''";
    const SEED_ARGV: [&str; 4] = ["git", "show", "two words", ""];
    const SEED_REFUSED: &str = "Template analysis refused";
    const WORKDIR_ATTRIBUTE: &str = "workdir";
    const EDITOR_WIDTH: u16 = 80;
    const EDITOR_HEIGHT: u16 = 32;
    const SEED_ACTION: &str = "Create template";
    const PREVIEW_ACTION: &str = "[Preview ^P]";
    const SAVE_ACTION: &str = "[Save ^S]";
    const CONFIRM_ACTION: &str = "Confirm all";
    const SCOPE_SECTION: &str = "[Scope]";
    const EDITOR_SECTIONS: [&str; 3] = ["[Rule]", "[Targets]", SCOPE_SECTION];

    struct NeverExecute;

    impl Tool for NeverExecute {
        fn name(&self) -> &str {
            TOOL
        }
        fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
            panic!("{NEVER_EXECUTE}")
        }
        fn schema(&self) -> Value {
            panic!("{NEVER_EXECUTE}")
        }
        fn parse(&self, _: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
            panic!("{NEVER_EXECUTE}")
        }
    }

    struct Authority(AuthorityCatalog);

    impl PermissionAuthorityProvider for Authority {
        fn acquire(
            &self,
            _: &Path,
        ) -> Result<Box<dyn PermissionAuthorityLease + '_>, PermissionEditError> {
            Ok(Box::new(Authority(self.0.clone())))
        }
    }

    impl PermissionAuthorityLease for Authority {
        fn catalog(&self) -> &AuthorityCatalog {
            &self.0
        }
    }

    #[derive(Clone)]
    struct ExampleAuthority {
        catalog: AuthorityCatalog,
        inputs: Arc<Mutex<Vec<Value>>>,
    }

    impl PermissionAuthorityProvider for ExampleAuthority {
        fn acquire(
            &self,
            _: &Path,
        ) -> Result<Box<dyn PermissionAuthorityLease + '_>, PermissionEditError> {
            Ok(Box::new(self.clone()))
        }
    }

    impl PermissionAuthorityLease for ExampleAuthority {
        fn catalog(&self) -> &AuthorityCatalog {
            &self.catalog
        }
        fn analyze_example(
            &self,
            _: &EditableAuthorityDescriptor,
            input: &Value,
        ) -> Result<PermissionExampleAnalysis, PermissionEditError> {
            self.inputs.lock().unwrap().push(input.clone());
            Err(PermissionEditError::Unavailable(EXAMPLE_UNAVAILABLE.into()))
        }
    }

    #[derive(Clone)]
    struct TemplateAuthority {
        catalog: AuthorityCatalog,
        analysis: TemplateAnalysis,
        sources: Arc<Mutex<Vec<TemplateSource>>>,
        refuse: bool,
    }

    impl PermissionAuthorityProvider for TemplateAuthority {
        fn acquire(
            &self,
            _: &Path,
        ) -> Result<Box<dyn PermissionAuthorityLease + '_>, PermissionEditError> {
            Ok(Box::new(self.clone()))
        }
    }

    impl PermissionAuthorityLease for TemplateAuthority {
        fn catalog(&self) -> &AuthorityCatalog {
            &self.catalog
        }

        fn analyze_template(
            &self,
            _: &EditableAuthorityDescriptor,
            source: &TemplateSource,
        ) -> Result<TemplateAnalysis, PermissionEditError> {
            self.sources.lock().unwrap().push(source.clone());
            if self.refuse {
                Err(PermissionEditError::Unavailable(SEED_REFUSED.into()))
            } else {
                Ok(self.analysis.clone())
            }
        }
    }

    fn authority() -> Arc<Authority> {
        let registered = RegisteredTool {
            tool: Arc::new(NeverExecute),
            source: ToolSource::Native {
                owner: OWNER.into(),
                contract: CONTRACT.into(),
                trusted: true,
            },
            effect: ToolEffect::Unknown,
        };
        Arc::new(Authority(AuthorityCatalog {
            revision: CONTRACT.into(),
            authorities: vec![EditableAuthorityDescriptor {
                key: TOOL.into(),
                source: TrustedToolSource::from_registered(&registered).unwrap(),
                resources: vec![ResourceCapability {
                    kind: PermissionResourceKind::Command,
                    selectors: vec![SelectorMode::CommandPattern],
                    access: vec![PermissionResourceAccess::Execute],
                    wildcard_access: false,
                    wildcard_protection: false,
                    attributes: Default::default(),
                }],
                arguments: vec![ArgumentMode::Unconstrained],
                families: Vec::new(),
                unrestricted_resources: false,
                unavailable: None,
            }],
        }))
    }

    fn durable_app() -> App {
        let mut app = test_app();
        app.permissions = Arc::new(PermissionManager::new_persistent_in(
            PermissionsConfig::default(),
            app.permissions.project_cwd(),
            Arc::default(),
            app.storage.clone(),
        ));
        app.permissions
            .set_permission_authority_provider(authority());
        app.conversation_permissions = ConversationPermissions::Pending;
        app.publish_conversation_permissions().unwrap();
        app.permission_ui = PermissionUi::default();
        app.open_permissions_picker().unwrap();
        app.finish_permission_jobs();
        app
    }

    fn draft(lifetime: PermissionLifetime) -> PermissionRuleDraft {
        PermissionRuleDraft {
            identity: IdentityDraft::Registered {
                key: TOOL.into(),
                family: None,
            },
            effect: StructuredPermissionEffect::Allow,
            project: if lifetime == PermissionLifetime::Project {
                ProjectDraft::Current
            } else {
                ProjectDraft::None
            },
            lifetime,
            resources: ResourcesDraft::Constrained(vec![ResourceDraft {
                original_index: None,
                kind: PermissionResourceKind::Command,
                selector: SelectorDraft::Replace(SelectorValue::CommandPattern(COMMAND.into())),
                access: GuardDraft::Equals(PermissionResourceAccess::Execute),
                protected: GuardDraft::Equals(false),
                attributes: Default::default(),
            }]),
            arguments: ArgumentsDraft::Unconstrained,
            label: Some(LABEL.into()),
        }
    }

    fn preview(app: &mut App, draft: PermissionRuleDraft) {
        let session = app.permission_ui.session.as_ref().unwrap();
        let revision = app
            .permissions_picker
            .editor_mut()
            .unwrap()
            .revision
            .saturating_add(1);
        let mut editor = ScopeEditor::new(draft.clone(), session.catalog().clone(), None);
        editor.revision = revision;
        app.permissions_picker.set_editor(editor);
        app.handle_permission_editor(EditorEvent::Preview {
            revision,
            draft: Box::new(draft),
        });
        app.finish_permission_jobs();
    }

    fn begin(app: &mut App, launch: EditorLaunch) {
        app.handle_permission_editor(EditorEvent::Begin(launch));
        app.finish_permission_jobs();
    }

    fn seed_app(refuse: bool) -> (App, Arc<TemplateAuthority>) {
        let mut app = durable_app();
        let mut catalog = authority().0.clone();
        let capability = &mut catalog.authorities[0].resources[0];
        capability.selectors.push(SelectorMode::CommandTemplate);
        capability
            .attributes
            .insert(WORKDIR_ATTRIBUTE.into(), vec![SelectorMode::Exact]);
        let mut context = pattern_suggestion_candidate(&app.permissions.project_cwd())
            .definition
            .context;
        context.tool_identity = TOOL.into();
        context.executable_identity = SEED_ARGV[0].into();
        let host = Arc::new(TemplateAuthority {
            catalog,
            analysis: TemplateAnalysis {
                context,
                argv: SEED_ARGV.into_iter().map(str::to_owned).collect(),
                roles: vec![
                    ArgumentRole::Executable,
                    ArgumentRole::Operation,
                    ArgumentRole::Data,
                    ArgumentRole::Data,
                ],
                option_like_data: BTreeSet::new(),
            },
            sources: Arc::default(),
            refuse,
        });
        app.permissions
            .set_permission_authority_provider(host.clone());
        app.open_permissions_picker().unwrap();
        app.finish_permission_jobs();
        begin(&mut app, EditorLaunch::New);
        (app, host)
    }

    fn click_editor_label(app: &mut App, label: &str) -> Option<EditorEvent> {
        let mut terminal = Terminal::new(TestBackend::new(EDITOR_WIDTH, EDITOR_HEIGHT)).unwrap();
        terminal
            .draw(|frame| {
                app.permissions_picker.view(frame, frame.area());
            })
            .unwrap();
        let buffer = terminal.backend().buffer();
        let (column, row) = (buffer.area.y..buffer.area.bottom())
            .find_map(|row| {
                let line: String = (buffer.area.x..buffer.area.right())
                    .map(|column| buffer[(column, row)].symbol())
                    .collect();
                line.find(label)
                    .map(|column| (buffer.area.x + line[..column].width() as u16, row))
            })
            .unwrap_or_else(|| panic!("Missing editor control {label}: {}", buffer_text(buffer)));
        let event = |kind| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        assert!(matches!(
            app.permissions_picker
                .handle_mouse(event(MouseEventKind::Down(MouseButton::Left))),
            PermissionsPickerAction::Consumed
        ));
        match app
            .permissions_picker
            .handle_mouse(event(MouseEventKind::Up(MouseButton::Left)))
        {
            PermissionsPickerAction::Consumed => None,
            PermissionsPickerAction::Editor(event) => Some(event),
            _ => panic!("unexpected picker action"),
        }
    }

    fn enter_editor_text(app: &mut App, label: &str, text: &str) {
        assert!(click_editor_label(app, label).is_none());
        let editor = app.permissions_picker.editor_mut().unwrap();
        assert!(editor.is_editing());
        editor.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        editor.handle_key(KeyEvent::from(KeyCode::Backspace));
        editor.handle_paste(text);
        assert!(editor.handle_key(KeyEvent::from(KeyCode::Enter)).is_none());
        assert!(!editor.is_editing());
    }

    fn seed_from_new_controls(app: &mut App, name: &str) -> EditorEvent {
        for label in [
            "Registered target",
            "[Targets]",
            "Add target",
            "Access",
            "Protection",
            "[Arguments]",
            "Whole-rule input",
            "[Targets]",
            "Command template",
        ] {
            assert!(click_editor_label(app, label).is_none());
        }
        enter_editor_text(app, "Source for analysis", SEED_COMMAND);
        let workdir = app.permissions.project_cwd().to_string_lossy().into_owned();
        enter_editor_text(app, "Analysis workdir", &workdir);
        enter_editor_text(app, "Template name", name);
        let event = click_editor_label(app, SEED_ACTION).unwrap();
        assert!(matches!(&event, EditorEvent::Seed { .. }));
        event
    }

    fn save(app: &mut App) {
        let validated = app.permission_ui.validated.as_ref().unwrap();
        app.handle_permission_editor(EditorEvent::Save {
            revision: validated.revision,
            acknowledged: validated.preview.requirements().clone(),
        });
        app.finish_permission_jobs();
    }

    #[test_case(PermissionLifetime::Conversation; "conversation")]
    #[test_case(PermissionLifetime::Project; "project")]
    #[test_case(PermissionLifetime::Global; "global")]
    fn new_permission_requires_current_review_and_durable_ack(lifetime: PermissionLifetime) {
        let mut app = durable_app();
        let before = app.permissions.structured_rule_inventory().unwrap().len();
        begin(&mut app, EditorLaunch::New);
        preview(&mut app, draft(lifetime));
        let validated = app.permission_ui.validated.as_ref().unwrap();
        assert!(!validated.preview.requirements().is_empty());
        app.handle_permission_editor(EditorEvent::Save {
            revision: validated.revision,
            acknowledged: BTreeSet::new(),
        });
        app.finish_permission_jobs();
        assert_eq!(
            app.permissions.structured_rule_inventory().unwrap().len(),
            before
        );
        let current = app.permissions_picker.editor_mut().unwrap().draft().clone();
        preview(&mut app, current);
        save(&mut app);
        assert_eq!(
            app.permissions.structured_rule_inventory().unwrap().len(),
            before + 1
        );
        assert_eq!(app.status_bar.flash_text(), Some(PERMISSION_SAVED));
        app.checkpoint_now();
        app.storage_writer
            .save_sync(Arc::clone(&app.state.session))
            .unwrap();
        let snapshot = app.permissions.conversation_permission_snapshot().unwrap();
        assert_eq!(
            app.state.session.meta.permission_generation,
            snapshot.revision.generation
        );
        assert_eq!(
            app.state.session.meta.structured_permission_rules,
            snapshot.records
        );
    }

    #[test_case(false; "revision_changed")]
    #[test_case(true; "project_changed")]
    fn stale_preview_reply_never_validates_a_different_draft(project_changed: bool) {
        let mut app = durable_app();
        begin(&mut app, EditorLaunch::New);
        let draft = draft(PermissionLifetime::Conversation);
        let catalog = app
            .permission_ui
            .session
            .as_ref()
            .unwrap()
            .catalog()
            .clone();
        app.permissions_picker
            .set_editor(ScopeEditor::new(draft.clone(), catalog, None));
        app.handle_permission_editor(EditorEvent::Preview {
            revision: 0,
            draft: Box::new(draft),
        });
        if project_changed {
            app.permissions.set_project(&app.permissions.project_cwd());
        } else {
            app.permissions_picker.editor_mut().unwrap().revision += 1;
        }
        app.finish_permission_jobs();
        assert!(app.permission_ui.validated.is_none());
    }

    #[test_case(PermissionLifetime::Project; "move_to_project")]
    #[test_case(PermissionLifetime::Global; "move_to_global")]
    fn edit_replaces_conversation_rule_and_checkpoint_cannot_resurrect_it(
        lifetime: PermissionLifetime,
    ) {
        let mut app = durable_app();
        begin(&mut app, EditorLaunch::New);
        preview(&mut app, draft(PermissionLifetime::Conversation));
        save(&mut app);
        let record = app
            .permissions
            .structured_conversation_rules_snapshot()
            .into_iter()
            .find(|record| record.is_active())
            .unwrap();
        begin(&mut app, EditorLaunch::Edit(Arc::new(record.clone())));
        let mut replacement = draft(lifetime);
        replacement.label = Some(NEXT_LABEL.into());
        preview(&mut app, replacement);
        save(&mut app);
        app.checkpoint_now();
        app.storage_writer
            .save_sync(Arc::clone(&app.state.session))
            .unwrap();
        let database = SessionDatabase::open_read_only(&app.storage).unwrap();
        let conversation = database
            .permission_snapshot(PermissionOwner::Conversation(app.state.session.id))
            .unwrap();
        assert!(
            !conversation
                .records
                .iter()
                .any(|rule| rule.id == record.id && rule.is_active())
        );
        assert!(
            app.permissions
                .structured_rule_inventory()
                .unwrap()
                .iter()
                .any(|rule| rule.label.as_deref() == Some(NEXT_LABEL) && rule.is_active())
        );
    }

    struct FailingPublication(SessionPermissionPublication);

    impl PermissionPublication for FailingPublication {
        fn snapshot(&self) -> Result<PermissionSnapshot, PermissionEditError> {
            self.0.snapshot()
        }
        fn commit(
            &self,
            _: &PreparedPermissionMutation,
        ) -> Result<PermissionCommitReceipt, PermissionEditError> {
            Err(PermissionEditError::Storage(WRITE_FAILED.into()))
        }
        fn receipt(
            &self,
            _: PermissionOperationId,
        ) -> Result<Option<PermissionCommitReceipt>, PermissionEditError> {
            Ok(None)
        }
    }

    #[test_case(false; "cancel")]
    #[test_case(true; "writer_failure")]
    fn failed_or_cancelled_edit_never_publishes(fail: bool) {
        let mut app = durable_app();
        let before = app.permissions.conversation_permission_snapshot().unwrap();
        if fail {
            app.permissions
                .attach_permission_publication(Arc::new(FailingPublication(
                    SessionPermissionPublication {
                        storage: app.storage.clone(),
                        session: app.state.session.id,
                        writer: app.storage_writer.permission_mutation_writer(),
                        snapshot: Arc::clone(app.conversation_permissions.published().unwrap()),
                    },
                )))
                .unwrap();
            app.permission_ui.context = Some(app.permissions.pattern_candidate_context());
        }
        begin(&mut app, EditorLaunch::New);
        preview(&mut app, draft(PermissionLifetime::Conversation));
        if fail {
            save(&mut app);
            assert!(app.permissions_picker.editor_mut().is_some());
            assert!(app.status_bar.flash_text().unwrap().contains(WRITE_FAILED));
        } else {
            app.handle_permission_editor(EditorEvent::Cancel);
        }
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
    }

    #[test_case(false; "prompt_preemption")]
    #[test_case(true; "new_session")]
    fn suspended_draft_survives_but_cannot_transfer_conversation_authority(new_session: bool) {
        let mut app = durable_app();
        let old = app.state.session.id;
        begin(&mut app, EditorLaunch::New);
        preview(&mut app, draft(PermissionLifetime::Conversation));
        let expected = app.permissions_picker.editor_mut().unwrap().draft().clone();
        if new_session {
            assert!(!app.reset_session().is_empty());
        } else {
            app.suspend_permission_editor();
        }
        assert!(app.permission_ui.validated.is_none());
        assert!(app.permission_ui.suspended.is_some());
        app.open_permissions_picker().unwrap();
        app.finish_permission_jobs();
        assert_eq!(
            app.permissions_picker.editor_mut().unwrap().draft(),
            &expected
        );
        if new_session {
            assert_ne!(app.state.session.id, old);
            // The replacement owns no row yet, so it holds no authority at all
            // rather than the authority it replaced.
            assert!(app.permissions.conversation_permission_snapshot().is_none());
            app.publish_conversation_permissions().unwrap();
            assert_eq!(
                app.permissions
                    .conversation_permission_snapshot()
                    .unwrap()
                    .revision
                    .owner,
                PermissionOwner::Conversation(app.state.session.id)
            );
            preview(&mut app, expected);
            assert!(app.permission_ui.validated.is_none());
        }
    }

    /// Publication fences conversation grants against the session's own row,
    /// so once it has attached the row outlives an empty session.
    #[test]
    fn a_published_session_keeps_its_empty_row() {
        let mut app = durable_app();
        app.checkpoint_now();
        let database = SessionDatabase::open_read_only(&app.storage).unwrap();
        let snapshot = database
            .permission_snapshot(PermissionOwner::Conversation(app.state.session.id))
            .unwrap();
        assert!(snapshot.revision.row_present);
        assert!(snapshot.records.is_empty());
        assert_eq!(
            app.permissions.conversation_permission_snapshot(),
            Some(snapshot)
        );
    }

    #[test_case(PermissionLifetime::Project; "project_copy")]
    #[test_case(PermissionLifetime::Global; "global_copy")]
    fn copy_leaves_source_and_revoke_is_a_separate_review(lifetime: PermissionLifetime) {
        let mut app = durable_app();
        begin(&mut app, EditorLaunch::New);
        preview(&mut app, draft(PermissionLifetime::Conversation));
        save(&mut app);
        let source = Arc::new(
            app.permissions
                .structured_conversation_rules_snapshot()
                .into_iter()
                .find(|record| record.is_active())
                .unwrap(),
        );
        begin(
            &mut app,
            EditorLaunch::Copy {
                source: Arc::clone(&source),
                draft: None,
            },
        );
        preview(&mut app, draft(lifetime));
        save(&mut app);
        assert!(
            app.permissions
                .structured_conversation_rules_snapshot()
                .iter()
                .any(|record| record.id == source.id && record.is_active())
        );
        app.request_permission_revoke(source.id.clone());
        app.finish_permission_jobs();
        let draft = app.permissions_picker.editor_mut().unwrap().draft().clone();
        preview(&mut app, draft);
        assert!(
            app.permissions
                .structured_conversation_rules_snapshot()
                .iter()
                .any(|record| record.id == source.id && record.is_active())
        );
        save(&mut app);
        assert!(
            !app.permissions
                .structured_conversation_rules_snapshot()
                .iter()
                .any(|record| record.id == source.id && record.is_active())
        );
    }

    fn picker_rows(app: &mut App) -> Vec<String> {
        let mut terminal = Terminal::new(TestBackend::new(EDITOR_WIDTH, EDITOR_HEIGHT)).unwrap();
        terminal
            .draw(|frame| {
                app.permissions_picker.view(frame, frame.area());
            })
            .unwrap();
        buffer_rows(terminal.backend().buffer())
    }

    #[test]
    fn scope_view_appears_only_in_edit() {
        let mut app = durable_app();
        begin(&mut app, EditorLaunch::New);
        preview(&mut app, draft(PermissionLifetime::Conversation));
        save(&mut app);
        let has_editor = |rows: &[String]| {
            EDITOR_SECTIONS
                .iter()
                .all(|section| rows.iter().any(|row| row.contains(section)))
        };
        let inventory = picker_rows(&mut app);
        assert!(!has_editor(&inventory), "{}", inventory.join("\n"));
        assert_plain(&inventory, "inventory");
        let PermissionsPickerAction::Editor(event) = app
            .permissions_picker
            .handle_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL))
        else {
            panic!("expected an edit launch");
        };
        app.handle_permission_editor(event);
        app.finish_permission_jobs();
        let edit = picker_rows(&mut app);
        assert!(has_editor(&edit), "{}", edit.join("\n"));
        assert!(click_editor_label(&mut app, SCOPE_SECTION).is_none());
        assert_plain(&picker_rows(&mut app), "edit scope");
    }

    #[test_case((); "discovery_is_evidence_only")]
    fn discovery_requires_current_explicit_authority_and_never_runs_the_sample(_: ()) {
        let mut app = durable_app();
        let before = app.permissions.conversation_permission_snapshot().unwrap();
        let candidate = pattern_suggestion_candidate(&app.permissions.project_cwd());
        begin(&mut app, EditorLaunch::Discover(Arc::new(candidate)));
        let proposed = app.permissions_picker.editor_mut().unwrap().draft().clone();
        preview(&mut app, proposed);
        assert!(app.permission_ui.validated.is_none());
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
        preview(&mut app, draft(PermissionLifetime::Conversation));
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
        save(&mut app);
        assert_eq!(
            app.permissions
                .structured_conversation_rules_snapshot()
                .iter()
                .filter(|record| record.is_active())
                .count(),
            1
        );
    }

    #[test_case("unchanged", false; "same_trusted_facts_keep_preview")]
    #[test_case("filter", true; "effective_tool_filter_changed_without_model_spec_change")]
    #[test_case("registry", true; "registered_capability_changed")]
    #[test_case("read_only", true; "strict_read_only_filter_changed")]
    #[test_case("reconnect", true; "explicit_reconnect_invalidates_before_network_work")]
    fn authority_context_changes_invalidate_backend_seals_and_preserve_drafts(
        change: &str,
        invalidated: bool,
    ) {
        let mut app = durable_app();
        let filter_changed = Arc::new(AtomicBool::new(false));
        let read_only = Arc::new(AtomicBool::new(false));
        let registry_revision = Arc::new(AtomicU64::new(REGISTRY_REVISION));
        app.permission_authority_factory = Some({
            let filter_changed = Arc::clone(&filter_changed);
            let read_only = Arc::clone(&read_only);
            let registry_revision = Arc::clone(&registry_revision);
            Arc::new(move |_, _, _, _, _| {
                let tool_filter = if filter_changed.load(Ordering::Acquire) {
                    ToolFilter::AllExcept(vec![TOOL.into()])
                } else {
                    ToolFilter::All
                };
                Ok(PermissionAuthorityBinding {
                    provider: authority(),
                    tool_filter: if read_only.load(Ordering::Acquire) {
                        ToolFilter::ReadOnly(Box::new(tool_filter))
                    } else {
                        tool_filter
                    },
                    registry_revision: registry_revision.load(Ordering::Acquire),
                })
            })
        });
        app.sync_permission_authority().unwrap();
        app.open_permissions_picker().unwrap();
        app.finish_permission_jobs();
        begin(&mut app, EditorLaunch::New);
        let expected = draft(PermissionLifetime::Conversation);
        preview(&mut app, expected.clone());
        let sealed = Arc::clone(&app.permission_ui.validated.as_ref().unwrap().preview);
        let context_before = app.permissions.pattern_candidate_context();
        let policy_before = app.permissions.conversation_permission_snapshot().unwrap();
        match change {
            "filter" => filter_changed.store(true, Ordering::Release),
            "registry" => {
                registry_revision.fetch_add(1, Ordering::AcqRel);
            }
            "read_only" => read_only.store(true, Ordering::Release),
            "reconnect" => app.invalidate_permission_authority(),
            "unchanged" => {}
            _ => panic!("{NEVER_EXECUTE}"),
        }
        app.sync_permission_authority().unwrap();
        assert_eq!(
            app.permissions.pattern_candidate_context() != context_before,
            invalidated
        );
        assert_eq!(app.permission_ui.validated.is_none(), invalidated);
        if invalidated {
            assert_eq!(
                app.permission_ui
                    .suspended
                    .as_mut()
                    .unwrap()
                    .editor_mut()
                    .unwrap()
                    .draft(),
                &expected
            );
            let confirmation = sealed.confirm(sealed.requirements()).unwrap();
            assert!(matches!(
                app.permissions
                    .commit_permission_edit(&sealed, &confirmation, &expected),
                Err(PermissionEditError::Conflict)
            ));
        }
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            policy_before
        );
    }

    #[test_case(false; "selected_plan_does_not_replace_committed_build")]
    #[test_case(true; "selected_build_does_not_replace_committed_plan")]
    fn authority_factory_receives_committed_mode_and_exact_session(planning: bool) {
        let mut app = durable_app();
        let session_id = SessionRef::from(app.state.session.id);
        let plan = PathBuf::from(PLAN_FILE);
        let bound = Some(PlanTarget::Local(plan.clone()));
        app.state.plan = PlanState::Drafting(plan.clone());
        let committed = if planning {
            AgentMode::Plan(plan)
        } else {
            AgentMode::Build
        };
        app.state.mode = if planning { Mode::Build } else { Mode::Plan };
        app.execution_mode = Some(Arc::new(ArcSwap::from_pointee(committed.clone())));
        let observed = Arc::new(Mutex::new(Vec::new()));
        app.permission_authority_factory = Some({
            let observed = observed.clone();
            Arc::new(move |_, mode, _, _, session| {
                assert_eq!(session.id, session_id);
                assert_eq!(session.plan, bound);
                observed.lock().unwrap().push(mode);
                Ok(PermissionAuthorityBinding {
                    provider: authority(),
                    tool_filter: ToolFilter::All,
                    registry_revision: REGISTRY_REVISION,
                })
            })
        });
        app.sync_permission_authority().unwrap();
        app.open_permissions_picker().unwrap();
        app.finish_permission_jobs();
        begin(&mut app, EditorLaunch::New);
        let observed = observed.lock().unwrap();
        assert_eq!(*observed, vec![committed.clone(), committed]);
    }

    #[test_case(json!({"command": "git show alpha", "workdir": "/different", "optional": null}); "json_workdir_and_null_are_forwarded_unchanged")]
    #[test_case(json!({"command": "git show alpha"}); "absent_fields_are_not_invented")]
    fn example_test_uses_typed_input_without_a_separate_workdir(input: Value) {
        let mut app = durable_app();
        let inputs = Arc::new(Mutex::new(Vec::new()));
        app.permissions
            .set_permission_authority_provider(Arc::new(ExampleAuthority {
                catalog: authority().0.clone(),
                inputs: Arc::clone(&inputs),
            }));
        app.open_permissions_picker().unwrap();
        app.finish_permission_jobs();
        begin(&mut app, EditorLaunch::New);
        preview(&mut app, draft(PermissionLifetime::Conversation));
        let before = app.permissions.conversation_permission_snapshot().unwrap();
        let revision = app.permission_ui.validated.as_ref().unwrap().revision;
        app.handle_permission_editor(EditorEvent::Test {
            revision,
            test_revision: 0,
            example: EditorTestExample {
                authority_key: TOOL.into(),
                input: input.clone(),
            },
        });
        app.finish_permission_jobs();
        assert_eq!(*inputs.lock().unwrap(), vec![input]);
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
    }

    #[test_case(false; "filter_changed_before_save_worker")]
    #[test_case(true; "filter_reply_after_discovery_preemption")]
    fn save_rechecks_factory_off_ui_thread_before_using_a_sealed_preview(preempt: bool) {
        let mut app = durable_app();
        let changed = Arc::new(AtomicBool::new(false));
        let ui_thread = thread::current().id();
        app.permission_authority_factory = Some({
            let changed = Arc::clone(&changed);
            Arc::new(move |_, _, _, _, _| {
                assert_ne!(thread::current().id(), ui_thread);
                Ok(PermissionAuthorityBinding {
                    provider: authority(),
                    tool_filter: if changed.load(Ordering::Acquire) {
                        ToolFilter::AllExcept(vec![TOOL.into()])
                    } else {
                        ToolFilter::All
                    },
                    registry_revision: REGISTRY_REVISION,
                })
            })
        });
        app.sync_permission_authority().unwrap();
        app.open_permissions_picker().unwrap();
        app.finish_permission_jobs();
        begin(&mut app, EditorLaunch::New);
        let draft = draft(PermissionLifetime::Conversation);
        preview(&mut app, draft.clone());
        let before = app.permissions.conversation_permission_snapshot().unwrap();
        let validated = app.permission_ui.validated.as_ref().unwrap();
        let event = EditorEvent::Save {
            revision: validated.revision,
            acknowledged: validated.preview.requirements().clone(),
        };
        changed.store(true, Ordering::Release);
        app.handle_permission_editor(event);
        if preempt {
            let pending = app.permission_ui.pending.as_mut().unwrap();
            let result = pending
                .reply
                .recv_timeout(super::PERMISSION_WRITE_TIMEOUT)
                .unwrap();
            let (sender, receiver) = flume::bounded(1);
            assert!(sender.send(result).is_ok());
            pending.reply = receiver;
            app.sync_pattern_discovery_context();
        }
        app.finish_permission_jobs();
        assert!(app.permission_ui.validated.is_none());
        assert_eq!(
            app.permission_ui
                .suspended
                .as_mut()
                .unwrap()
                .editor_mut()
                .unwrap()
                .draft(),
            &draft
        );
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
        let context = app.permission_ui.authority_context.as_ref().unwrap();
        assert!(!context.binding.tool_filter.matches(TOOL));
    }

    #[test_case(LABEL; "named_literal_template")]
    #[test_case(NEXT_LABEL; "another_template_name")]
    fn first_template_from_new_controls_requires_review_before_durable_commit(name: &str) {
        let (mut app, host) = seed_app(false);
        let before = app.permissions.conversation_permission_snapshot().unwrap();
        let event = seed_from_new_controls(&mut app, name);
        let EditorEvent::Seed {
            source, revision, ..
        } = &event
        else {
            panic!("expected seed");
        };
        let source = source.clone();
        let seed_revision = *revision;
        app.handle_permission_editor(event);
        app.finish_permission_jobs();
        assert!(app.permission_ui.validated.is_none());
        let draft = app.permissions_picker.editor_mut().unwrap().draft().clone();
        let ResourcesDraft::Constrained(resources) = &draft.resources else {
            panic!("expected command target");
        };
        let SelectorDraft::Replace(SelectorValue::CommandTemplate {
            definition,
            source: retained,
        }) = &resources[0].selector
        else {
            panic!("expected host seed");
        };
        assert_eq!(retained.as_ref(), Some(&source));
        assert_eq!(definition.name, name);
        assert_eq!(definition.context, host.analysis.context);
        assert!(definition.slots.is_empty());
        assert_eq!(definition.combinations, SlotCombinations::Independent);
        assert_eq!(
            definition.argv,
            host.analysis
                .argv
                .iter()
                .zip(&host.analysis.roles)
                .map(|(value, role)| PatternToken::Exact {
                    value: value.clone(),
                    role: role.clone()
                })
                .collect::<Vec<_>>()
        );
        assert_eq!(
            resources[0].attributes.get(WORKDIR_ATTRIBUTE),
            Some(&SelectorDraft::Replace(SelectorValue::Exact(
                definition.context.effective_workdir.clone()
            )))
        );
        assert!(app.permissions_picker.editor_mut().unwrap().revision() > seed_revision);
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
        assert!(click_editor_label(&mut app, SAVE_ACTION).is_none());
        let preview = click_editor_label(&mut app, PREVIEW_ACTION).unwrap();
        app.handle_permission_editor(preview);
        app.finish_permission_jobs();
        assert!(app.permission_ui.validated.is_some());
        assert!(click_editor_label(&mut app, SAVE_ACTION).is_none());
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
        assert!(click_editor_label(&mut app, CONFIRM_ACTION).is_none());
        let save = click_editor_label(&mut app, SAVE_ACTION).unwrap();
        app.handle_permission_editor(save);
        app.finish_permission_jobs();
        let snapshot = app.permissions.conversation_permission_snapshot().unwrap();
        assert_eq!(snapshot.records.len(), before.records.len() + 1);
        assert_eq!(
            snapshot.records.last().unwrap().rule.resources[0].selector,
            PermissionResourceSelector::CommandTemplate {
                definition: definition.clone()
            }
        );
        assert!(app.permissions.pattern_proposal_inventory().2.is_empty());
        let analyzed = host.sources.lock().unwrap();
        assert!(analyzed.len() >= 2);
        assert!(analyzed.iter().all(|analyzed| analyzed == &source));
    }

    #[test_case(false; "host_refusal")]
    #[test_case(true; "empty_template_name")]
    fn seed_failure_retains_source_and_can_be_retried(invalid_name: bool) {
        let (mut app, _host) = seed_app(!invalid_name);
        let before = app.permissions.conversation_permission_snapshot().unwrap();
        let name = if invalid_name { "" } else { LABEL };
        let event = seed_from_new_controls(&mut app, name);
        let EditorEvent::Seed { source, .. } = &event else {
            panic!("expected seed");
        };
        let source = source.clone();
        let draft = app.permissions_picker.editor_mut().unwrap().draft().clone();
        app.handle_permission_editor(event);
        app.finish_permission_jobs();
        assert_eq!(app.permissions_picker.editor_mut().unwrap().draft(), &draft);
        assert!(app.permission_ui.validated.is_none());
        assert!(app.status_bar.flash_text().is_some());
        if !invalid_name {
            assert!(app.status_bar.flash_text().unwrap().contains(SEED_REFUSED));
        }
        assert!(
            matches!(click_editor_label(&mut app, SEED_ACTION), Some(EditorEvent::Seed { source: retained, .. }) if retained == source)
        );
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
    }

    #[test_case(false; "changed_revision")]
    #[test_case(true; "suspended_editor")]
    fn completed_seed_reply_cannot_apply_after_preemption(suspend: bool) {
        let (mut app, _host) = seed_app(false);
        let event = seed_from_new_controls(&mut app, LABEL);
        let draft = app.permissions_picker.editor_mut().unwrap().draft().clone();
        let before = app.permissions.conversation_permission_snapshot().unwrap();
        app.handle_permission_editor(event);
        let pending = app.permission_ui.pending.as_mut().unwrap();
        let result = pending
            .reply
            .recv_timeout(super::PERMISSION_WRITE_TIMEOUT)
            .unwrap();
        assert!(matches!(
            &result,
            Ok(PermissionReply::Analyzed { result: Ok(_), .. })
        ));
        let (sender, receiver) = flume::bounded(1);
        assert!(sender.send(result).is_ok());
        pending.reply = receiver;
        if suspend {
            app.suspend_permission_editor();
        } else {
            app.permissions_picker.editor_mut().unwrap().revision += 1;
        }
        app.finish_permission_jobs();
        let editor = if suspend {
            app.permission_ui
                .suspended
                .as_mut()
                .unwrap()
                .editor_mut()
                .unwrap()
        } else {
            app.permissions_picker.editor_mut().unwrap()
        };
        assert_eq!(editor.draft(), &draft);
        assert!(app.permission_ui.validated.is_none());
        assert_eq!(
            app.permissions.conversation_permission_snapshot().unwrap(),
            before
        );
    }

    #[test_case((); "busy_worker")]
    fn seed_rejected_by_busy_worker_can_be_resubmitted(_: ()) {
        let (mut app, host) = seed_app(false);
        let event = seed_from_new_controls(&mut app, LABEL);
        assert!(app.permission_job(None, false, |_| Ok(PermissionReply::Refreshed(false))));
        app.handle_permission_editor(event);
        app.finish_permission_jobs();
        assert!(host.sources.lock().unwrap().is_empty());
        let retry = click_editor_label(&mut app, SEED_ACTION).unwrap();
        app.handle_permission_editor(retry);
        app.finish_permission_jobs();
        assert_eq!(host.sources.lock().unwrap().len(), 1);
        let ResourcesDraft::Constrained(resources) = &app
            .permissions_picker
            .editor_mut()
            .unwrap()
            .draft()
            .resources
        else {
            panic!("expected command target");
        };
        assert!(matches!(
            resources[0].selector,
            SelectorDraft::Replace(SelectorValue::CommandTemplate { .. })
        ));
    }
}
