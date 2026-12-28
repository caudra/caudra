use std::collections::{HashMap, HashSet};
use std::iter;
use std::path::Path;
use std::sync::Arc;

use caudra_providers::{
    DocumentSource, HistoryItem, HistoryItemKind, HistoryProjectionError, ImageSource, UserOrigin,
    active_history_items, resolve_history_head,
};
use caudra_storage::background::TaskRecord;
use caudra_storage::id::OutputId;
use caudra_storage::id::{ItemId, MessageId, SessionId, SessionRef};
use caudra_storage::plans::{PlanFile, create_plan_file};
use caudra_storage::sessions::{
    FORK_NUMBER_CLOSE, FORK_NUMBER_OPEN, PermissionMode, SessionDatabase, SessionError,
    SessionMeta, StoredImage, StoredMode, StoredPlanTarget, StoredSubagent, StoredSubagentTaskSpec,
    StreamFacts, split_fork_title,
};
use caudra_storage::spaces::SpaceError;
use caudra_storage::turn_totals::TurnTotals;
use caudra_storage::{StateDir, StorageError};
use serde_json::Value;
use thiserror::Error;

use crate::background::forked_record;
use crate::prompt::{HOOKS_MARKER, STANDING_KINDS};
use crate::session::anchor::{AnchorError, HistoryAnchor};
use crate::session::changes::{RevertTarget, resolve_anchor_target};
use crate::session::control::{ForkDraft, ForkPlace};
use crate::tools::is_container_tool;
use crate::tools::native::plan::PlanTarget;
use crate::{
    History, StoredSession, active_task_history_versions_with_outputs, recover_session_activity,
    spaces,
};

const REMINDER_OPEN: &str = "<system-reminder>";
const TASK_METADATA_OPEN: &str = "<task_metadata>";
const TASK_METADATA_CLOSE: &str = "</task_metadata>";
const TASK_ID_PREFIX: &str = "task_id: ";
pub const PLAN_COPY_FAILED: &str = "Could not copy the plan to the new session";

#[derive(Debug, Error)]
pub enum SessionForkError {
    #[error("fork target session {0} must differ from its source")]
    SameSession(SessionRef),
    #[error("fork target session {0} already exists")]
    TargetExists(SessionRef),
    #[error("check whether fork target session {target} exists: {source}")]
    TargetLookup {
        target: SessionRef,
        source: Box<SessionError>,
    },
    #[error("resolve the history to fork: {0}")]
    History(Box<HistoryProjectionError>),
    #[error("{0} is no prompt in the conversation to fork")]
    UnknownPrompt(MessageId),
    #[error(transparent)]
    Anchor(AnchorError),
    #[error("save fork session {target}: {source}")]
    Save {
        target: SessionRef,
        source: Box<SessionError>,
    },
    #[error("number the fork: {0}")]
    Number(Box<SessionError>),
    #[error("read the task runs to fork: {0}")]
    Tasks(Box<SessionError>),
    #[error("read the space to fork: {0}")]
    Space(#[from] SpaceError),
}

impl From<HistoryProjectionError> for SessionForkError {
    fn from(error: HistoryProjectionError) -> Self {
        Self::History(Box::new(error))
    }
}

/// An anchor the conversation lacks, or one it could not read for.
impl From<AnchorError> for SessionForkError {
    fn from(error: AnchorError) -> Self {
        match error {
            AnchorError::History(error) => error.into(),
            error => Self::Anchor(error),
        }
    }
}

/// Where a fork lands and what it keeps of its source's authority.
pub struct ForkTarget<'a> {
    pub id: &'a SessionRef,
    pub cwd: &'a str,
    /// Conversation approval rules never carry over; the mode does only when
    /// the caller passes one.
    pub permission_mode: Option<PermissionMode>,
    pub start: ForkStart,
}

/// What a fork starts with that its source's record may not hold yet: what the
/// running source selected, its own copy of the source's plan, and the prompt
/// it hands back to edit.
#[derive(Default)]
pub struct ForkStart {
    pub mode: Option<StoredMode>,
    /// Kept from the source's record when `None`.
    pub system_prompt_profile: Option<String>,
    pub plan: Option<ForkedPlan>,
    pub draft: Option<ForkDraft>,
    /// Keeps the source's item ids instead of fresh ones, as a tab's fork always has.
    pub keeps_item_ids: bool,
}

pub struct ForkedPlan {
    pub target: PlanTarget,
    /// Whether the source's plan was ready to implement.
    pub written: bool,
}

/// Copies `source`'s `plan` into a document of its own for the fork `owner`, so
/// the fork revises a plan of its own, ready to implement if the source's was.
pub fn copy_plan(
    storage: &StateDir,
    source: &StoredSession,
    plan: ForkedPlan,
) -> Result<ForkedPlan, String> {
    let cwd = Path::new(&source.cwd);
    let PlanTarget::Local(path) = plan.target;
    let content = PlanFile::new(cwd.join(path))
        .and_then(|plan| plan.read())
        .map_err(|error| error.to_string())?;
    let target = PlanTarget::Local(
        create_plan_file(storage, cwd, &content).map_err(|error| error.to_string())?,
    );
    Ok(ForkedPlan {
        target,
        written: plan.written,
    })
}

impl<'a> ForkTarget<'a> {
    /// The fork of `source` into `id`: in `place` when given, else in its
    /// source's directory.
    pub fn placed(
        id: &'a SessionRef,
        source: &'a StoredSession,
        place: Option<&'a ForkPlace>,
        permission_mode: Option<PermissionMode>,
    ) -> Self {
        Self {
            id,
            cwd: place.map_or(source.cwd.as_str(), |place| place.cwd.as_str()),
            permission_mode,
            start: ForkStart::default(),
        }
    }
}

/// Binds `plan` as the session's plan, as its record keeps it.
pub fn bind_plan(meta: &mut SessionMeta, plan: PlanTarget) {
    let PlanTarget::Local(path) = plan;
    let path = path.to_string_lossy().into_owned();
    meta.plan_path = Some(path.clone());
    meta.plan_target = Some(StoredPlanTarget::LocalPath { path });
}

/// The title the next fork of a session titled `title` takes: its base title,
/// numbered one past the highest fork of that base among `siblings` and
/// `title` itself, so a fork of a fork counts with its source's forks.
pub fn fork_title<'a>(title: &str, siblings: impl IntoIterator<Item = &'a str>) -> String {
    let (base, own_number) = split_fork_title(title);
    let number = siblings
        .into_iter()
        .filter_map(|sibling| {
            let (candidate, number) = split_fork_title(sibling);
            (candidate == base).then_some(number).flatten()
        })
        .chain(own_number)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    format!("{base}{FORK_NUMBER_OPEN}{number}{FORK_NUMBER_CLOSE}")
}

/// The title of `source`'s next fork, numbered among the sessions of its directory.
fn next_fork_title(storage: &StateDir, source: &StoredSession) -> Result<String, SessionError> {
    let siblings = StoredSession::list(&source.cwd, storage)?;
    Ok(fork_title(
        &source.title,
        siblings.iter().map(|sibling| sibling.title.as_str()),
    ))
}

/// Where a conversation stood before one of its prompts: the item that
/// prompt followed, and what the user wrote, which a rewind hands back.
#[derive(Debug, Clone, PartialEq)]
pub struct BeforePrompt {
    /// The prompt's message, the group id its items share.
    pub message: MessageId,
    /// `None` when the prompt opened the conversation.
    pub head: Option<ItemId>,
    /// The first item of the prompt's message, where a file revert measures from.
    pub first: ItemId,
    pub text: String,
    pub images: Vec<ImageSource>,
    /// The PDFs it carried, as stored: their bytes stay in the media store.
    pub documents: Vec<DocumentSource>,
}

/// The point before the user prompt committed as `message`, the group id its
/// items share. `None` when no such prompt is among `items`.
pub fn before_prompt(items: &[HistoryItem], message: MessageId) -> Option<BeforePrompt> {
    let group: Vec<_> = items
        .iter()
        .filter(|item| item.group_id == message)
        .collect();
    if !group
        .iter()
        .any(|item| matches!(item.kind, HistoryItemKind::User { .. }))
    {
        return None;
    }
    let first = group.first()?;
    let display_text = group.iter().find_map(|item| match &item.kind {
        HistoryItemKind::User {
            display_text: Some(text),
            ..
        } if !text.is_empty() => Some(text.clone()),
        _ => None,
    });
    let text = display_text.unwrap_or_else(|| {
        group
            .iter()
            .filter_map(|item| match &item.kind {
                HistoryItemKind::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    });
    let images = group
        .iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::User { images, .. } => Some(images.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    let documents = group
        .iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::User { documents, .. } => Some(documents.iter().cloned()),
            _ => None,
        })
        .flatten()
        .collect();
    Some(BeforePrompt {
        message,
        head: first.parent_id,
        first: first.id,
        text,
        images,
        documents,
    })
}

/// The message the user prompted last among `items`: the newest typed turn,
/// never a delivery from a task, hook, autopilot or peer.
pub fn last_prompt(items: &[HistoryItem]) -> Option<MessageId> {
    items.iter().rev().find_map(|item| match &item.kind {
        HistoryItemKind::User {
            origin: UserOrigin::Turn,
            task_event: None,
            hook_event: None,
            autopilot_event: None,
            peer_event: None,
            standing_reminder: None,
            ..
        } => Some(item.group_id),
        _ => None,
    })
}

/// The prompt that started the run going on `items`, the session's live conversation, past the
/// standing reminders the run announced after it. What a task, hook, autopilot or peer sent is
/// never such a reminder, whatever it says.
pub fn running_prompt(items: &[HistoryItem]) -> Option<BeforePrompt> {
    let started = items.iter().rev().find(|item| match &item.kind {
        HistoryItemKind::User {
            origin: UserOrigin::Observation,
            task_event: None,
            hook_event: None,
            autopilot_event: None,
            peer_event: None,
            standing_reminder: typed,
            text,
            ..
        } => typed.is_none() && !standing_reminder(text),
        HistoryItemKind::User {
            origin: UserOrigin::Turn | UserOrigin::Observation,
            ..
        } => true,
        _ => false,
    })?;
    before_prompt(items, started.group_id)
}

/// Whether `text` is a standing reminder a run announces, such as its environment. Each names
/// its kind in a heading right below the opening tag.
fn standing_reminder(text: &str) -> bool {
    let mut lines = text.lines();
    lines.next() == Some(REMINDER_OPEN)
        && lines.next().is_some_and(|heading| {
            STANDING_KINDS
                .iter()
                .copied()
                .flatten()
                .chain(&[HOOKS_MARKER])
                .any(|marker| marker.trim_end() == heading)
        })
}

/// Copies the active branch of `source`, the subagent histories it reaches,
/// and the tool outputs they reference into a new stored session, in one
/// save that leaves no fork behind when any part fails. The caller holds
/// `target.id`'s lease. Returns the fork's history, rebased onto fresh item
/// ids unless `target` keeps them.
pub fn fork_stored_session(
    storage: &StateDir,
    source: &StoredSession,
    target: ForkTarget<'_>,
) -> Result<Vec<HistoryItem>, SessionForkError> {
    let active = active_history_items(source.messages(), active_head(source))?;
    fork_history(storage, source, target, active)
}

/// As [`fork_stored_session`], but only as far as `at` reaches: before a prompt, which the
/// fork drafts unless `target` brings a draft of its own, or through what a revert at `at`
/// keeps.
pub fn fork_stored_session_at(
    storage: &StateDir,
    source: &StoredSession,
    mut target: ForkTarget<'_>,
    at: &HistoryAnchor,
) -> Result<Vec<HistoryItem>, SessionForkError> {
    let head = match at {
        HistoryAnchor::Prompt { message } => {
            let prompt = stored_prompt(source, *message)?;
            target.start.draft.get_or_insert(ForkDraft {
                text: prompt.text,
                images: prompt.images,
            });
            prompt.head
        }
        at => stored_anchor_target(source, at)?.head,
    };
    fork_stored_session_through(storage, source, target, head)
}

/// As [`fork_stored_session`], but only as far as `head`, an item of the source's
/// conversation, or none of it.
pub fn fork_stored_session_through(
    storage: &StateDir,
    source: &StoredSession,
    target: ForkTarget<'_>,
    head: Option<ItemId>,
) -> Result<Vec<HistoryItem>, SessionForkError> {
    let kept = active_history_items(source.messages(), head)?;
    fork_history(storage, source, target, kept)
}

/// Where a fork of `source` at `at` ends, and the prompt it drafts, as a revert there would
/// leave the conversation.
pub fn stored_anchor_target(
    source: &StoredSession,
    at: &HistoryAnchor,
) -> Result<RevertTarget, AnchorError> {
    resolve_anchor_target(source.messages(), active_head(source), at)
}

/// The prompt committed as `message` on `source`'s active branch.
pub fn stored_prompt(
    source: &StoredSession,
    message: MessageId,
) -> Result<BeforePrompt, SessionForkError> {
    let active = active_history_items(source.messages(), active_head(source))?;
    before_prompt(&active, message).ok_or(SessionForkError::UnknownPrompt(message))
}

fn active_head(source: &StoredSession) -> Option<ItemId> {
    resolve_history_head(
        source.messages(),
        source.meta.history_head,
        source.meta.pending_revert.is_some(),
    )
}

fn fork_history(
    storage: &StateDir,
    source: &StoredSession,
    target: ForkTarget<'_>,
    active: Vec<HistoryItem>,
) -> Result<Vec<HistoryItem>, SessionForkError> {
    if target.id.id() == source.id {
        return Err(SessionForkError::SameSession(target.id.clone()));
    }
    ensure_fork_target_available(storage, target.id)?;
    let tasks = ReachableTasks::of(&active, source);
    let keeps_ids = target.start.keeps_item_ids;
    let copy = |items: Vec<HistoryItem>| {
        if keeps_ids {
            Ok(items)
        } else {
            rebase_history(items)
        }
    };
    let prompts = prompt_groups(&active);
    let history = copy(active)?;
    let turn_totals = prompts
        .iter()
        .zip(prompt_groups(&history))
        .filter_map(|(kept, prompt)| Some((prompt, source.turn_totals().get(kept)?.clone())))
        .collect();
    let subagent_histories = tasks
        .histories(source)
        .map(|(task_id, items)| {
            copy(items.as_ref().clone()).map(|history| (task_id.clone(), history))
        })
        .collect::<Result<HashMap<_, _>, _>>()?;
    save_fork(
        storage,
        source,
        &target,
        &history,
        subagent_histories,
        turn_totals,
        &tasks.ids,
    )?;
    Ok(history)
}

/// `source`'s records of the runs of `task_ids` that a call in `call_ids`
/// started, each as a fork that keeps those calls holds it.
pub fn forked_task_runs(
    storage: &StateDir,
    source: SessionId,
    task_ids: &HashSet<String>,
    call_ids: &HashSet<String>,
) -> Result<Vec<TaskRecord>, SessionError> {
    if task_ids.is_empty() {
        return Ok(Vec::new());
    }
    let records = SessionDatabase::open_state(storage)?
        .background_tasks_of_calls(source, task_ids, call_ids)?;
    Ok(records.into_iter().map(forked_record).collect())
}

/// The group of each prompt `items` hold, in order, which a copy that
/// rebases the items keeps in the same order under new ids.
fn prompt_groups(items: &[HistoryItem]) -> Vec<MessageId> {
    let mut groups = Vec::new();
    for item in items {
        if matches!(
            item.kind,
            HistoryItemKind::User {
                origin: UserOrigin::Turn,
                ..
            }
        ) && groups.last() != Some(&item.group_id)
        {
            groups.push(item.group_id);
        }
    }
    groups
}

fn ensure_fork_target_available(
    storage: &StateDir,
    target: &SessionRef,
) -> Result<(), SessionForkError> {
    match crate::load_stored_session(target.id(), storage) {
        Ok(_) => Err(SessionForkError::TargetExists(target.clone())),
        Err(SessionError::Storage(StorageError::NotFound(_))) => Ok(()),
        Err(source) => Err(SessionForkError::TargetLookup {
            target: target.clone(),
            source: Box::new(source),
        }),
    }
}

fn rebase_history(items: Vec<HistoryItem>) -> Result<Vec<HistoryItem>, HistoryProjectionError> {
    let messages = History::restored(items)?.into_vec();
    Ok(History::new(messages).into_items())
}

/// Every output `histories` reference, each once.
pub fn history_output_ids<'a>(
    histories: impl IntoIterator<Item = &'a [HistoryItem]>,
) -> Vec<OutputId> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for item in histories.into_iter().flatten() {
        let output_refs = match &item.kind {
            HistoryItemKind::ToolResult {
                output_ref: Some(output_ref),
                ..
            } => std::slice::from_ref(output_ref),
            HistoryItemKind::AssistantText {
                retained_output_refs,
                ..
            }
            | HistoryItemKind::User {
                retained_output_refs,
                ..
            } => retained_output_refs,
            _ => &[],
        };
        for output_ref in output_refs {
            if seen.insert(&output_ref.id) {
                ids.push(output_ref.id.clone());
            }
        }
    }
    ids
}

fn save_fork(
    storage: &StateDir,
    source: &StoredSession,
    target: &ForkTarget<'_>,
    history: &[HistoryItem],
    subagent_histories: HashMap<String, Vec<HistoryItem>>,
    turn_totals: HashMap<MessageId, TurnTotals>,
    task_ids: &HashSet<String>,
) -> Result<(), SessionForkError> {
    let mut fork = StoredSession::new(&source.model, target.cwd);
    fork.id = target.id.id();
    fork.set_space(spaces::of_session(storage, source.id, source.space())?);
    let ForkStart {
        mode,
        system_prompt_profile,
        plan,
        draft,
        keeps_item_ids: _,
    } = &target.start;
    fork.meta.mode = *mode;
    fork.meta.system_prompt_profile = system_prompt_profile
        .clone()
        .or_else(|| source.meta.system_prompt_profile.clone());
    fork.meta.permission_mode = target.permission_mode.clone();
    fork.meta.thinking = source.meta.thinking.clone();
    fork.meta.fast = source.meta.fast;
    if let Some(plan) = plan {
        bind_plan(&mut fork.meta, plan.target.clone());
        fork.meta.plan_written = plan.written;
    }
    if let Some(draft) = draft {
        fork.meta.input_draft = Some(draft.text.clone());
        fork.meta.input_draft_images = draft.images.iter().map(StoredImage::from).collect();
    }
    fork.replace_messages(history.to_vec());
    for (prompt, totals) in turn_totals {
        fork.set_turn_totals(prompt, totals);
    }
    fork.set_title(
        next_fork_title(storage, source)
            .map_err(|error| SessionForkError::Number(Box::new(error)))?,
    );
    fork.copy_saved_outputs_from(
        source.id,
        history_output_ids(
            iter::once(history).chain(subagent_histories.values().map(Vec::as_slice)),
        ),
    );
    let mut stored_tool_ids = all_tool_call_ids(history);
    for history in subagent_histories.values() {
        stored_tool_ids.extend(all_tool_call_ids(history));
    }
    fork.copy_background_tasks_from(
        source.id,
        forked_task_runs(storage, source.id, task_ids, &stored_tool_ids)
            .map_err(|error| SessionForkError::Tasks(Box::new(error)))?,
    );
    let copied_task_ids: HashSet<String> = subagent_histories.keys().cloned().collect();
    let versions = active_task_history_versions_with_outputs(history, |call_id| {
        source.tool_outputs().get(call_id).map(Arc::as_ref)
    });
    for (task_id, history) in subagent_histories {
        if let Some(version_id) = versions
            .get(&task_id)
            .filter(|version| *version != &task_id)
        {
            fork.set_subagent_history(
                version_id.clone(),
                history.clone(),
                Some(StoredSubagentTaskSpec::version()),
            );
        }
        let spec = source.subagent_task_specs().get(&task_id).cloned();
        fork.set_subagent_history(task_id, history, spec);
    }
    fork.set_subagents(
        source
            .subagents()
            .iter()
            .filter(|subagent| copied_task_ids.contains(&subagent.tool_use_id))
            .cloned()
            .collect(),
    );
    for tool_id in stored_tool_ids {
        if let Some(record) = source.tool_records().get(&tool_id) {
            fork.amend_tool_record(&tool_id, |kept| kept.clone_from(record));
        }
        if let Some(output) = source.tool_outputs().get(&tool_id) {
            fork.insert_tool_output(tool_id, output.as_ref().clone());
        }
    }
    fork.meta.activity = None;
    fork.meta.activity = Some(recover_session_activity(&fork));
    fork.save(storage).map_err(|source| SessionForkError::Save {
        target: target.id.clone(),
        source: Box::new(source),
    })
}

/// The subagent tasks a history still reaches, and the version stream each
/// one selected.
pub(crate) struct ReachableTasks {
    pub(crate) ids: HashSet<String>,
    pub(crate) versions: HashMap<String, String>,
}

/// What the reachability walk reads of a subagent stream's history: the calls
/// it makes, the ids its compactions retained, and which calls are to a
/// container tool, beside the calls its results answer.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct StreamEdges {
    calls: Vec<String>,
    retained: Vec<String>,
    containers: Vec<String>,
    results: Vec<String>,
}

impl StreamEdges {
    /// The ids whose child subagents the stream activates, as
    /// [`crate::history_tool_call_ids`] reads them from its items.
    fn activated(&self) -> impl Iterator<Item = &String> {
        self.calls.iter().chain(&self.retained)
    }

    /// The ids of the calls and results the stream holds.
    pub(crate) fn call_ids(&self) -> impl Iterator<Item = &String> {
        self.calls.iter().chain(&self.results)
    }
}

impl From<StreamFacts> for StreamEdges {
    fn from(facts: StreamFacts) -> Self {
        let containers = facts
            .calls
            .iter()
            .filter(|(_, name)| name.as_deref().is_some_and(is_container_tool))
            .map(|(call_id, _)| call_id.clone())
            .collect();
        Self {
            calls: facts
                .calls
                .into_iter()
                .map(|(call_id, _)| call_id)
                .collect(),
            retained: facts.retained,
            containers,
            results: facts.results,
        }
    }
}

/// The edges of the subagent streams a session holds unread, by stream.
pub(crate) type UnreadEdges = HashMap<String, StreamEdges>;

impl ReachableTasks {
    pub(crate) fn of(history: &[HistoryItem], session: &StoredSession) -> Self {
        Self::with_unread(history, session, &UnreadEdges::new())
    }

    /// [`Self::of`] for a session whose unread streams `unread` holds the
    /// edges of.
    pub(crate) fn with_unread(
        history: &[HistoryItem],
        session: &StoredSession,
        unread: &UnreadEdges,
    ) -> Self {
        let mut ids = reachable_subagent_ids_with_unread(history, session, unread);
        let mut versions = active_task_history_versions_with_outputs(history, |call_id| {
            session.tool_outputs().get(call_id).map(Arc::as_ref)
        });
        ids.extend(versions.keys().cloned());
        for subagent in session.subagents() {
            if ids.contains(&subagent.tool_use_id)
                && !versions.contains_key(&subagent.tool_use_id)
                && let Some(version_id) = &subagent.parent_tool_use_id
                && session.has_subagent_stream(version_id)
            {
                versions.insert(subagent.tool_use_id.clone(), version_id.clone());
            }
        }
        Self { ids, versions }
    }

    /// Each reachable task's selected history. A stream that only serves as
    /// another task's selected version is not a task of its own.
    pub(crate) fn histories<'a>(
        &'a self,
        session: &'a StoredSession,
    ) -> impl Iterator<Item = (&'a String, &'a Arc<Vec<HistoryItem>>)> {
        self.selected_streams(session)
            .filter_map(|(task_id, stream)| {
                session
                    .subagent_messages()
                    .get(stream)
                    .map(|items| (task_id, items))
            })
    }

    /// Each reachable task with the stream its selected history is stored
    /// in, read in or not.
    pub(crate) fn selected_streams<'a>(
        &'a self,
        session: &'a StoredSession,
    ) -> impl Iterator<Item = (&'a String, &'a String)> {
        let version_ids: HashSet<&str> = self
            .versions
            .iter()
            .filter_map(|(task_id, version_id)| {
                (task_id != version_id && session.has_subagent_stream(version_id))
                    .then_some(version_id.as_str())
            })
            .collect();
        self.ids
            .iter()
            .filter(move |task_id| !version_ids.contains(task_id.as_str()))
            .filter_map(|task_id| {
                let stream = self.versions.get(task_id).unwrap_or(task_id);
                session
                    .has_subagent_stream(stream)
                    .then_some((task_id, stream))
            })
    }
}

#[cfg(test)]
pub(crate) fn reachable_subagent_ids(
    history: &[HistoryItem],
    session: &StoredSession,
) -> HashSet<String> {
    reachable_subagent_ids_with_unread(history, session, &UnreadEdges::new())
}

fn reachable_subagent_ids_with_unread(
    history: &[HistoryItem],
    session: &StoredSession,
    unread: &UnreadEdges,
) -> HashSet<String> {
    let mut walk = SubagentWalk::new(session, unread);
    let tasks = walk.task_ids(history);
    walk.reach_all(tasks);
    walk.activate_all(crate::history_tool_call_ids(history));
    walk.drain();
    // A conversation whose compactions retained calls is not legacy, though none was a task.
    let retains_calls = history.iter().any(|item| {
        matches!(
            &item.kind,
            HistoryItemKind::AssistantText {
                retained_subagent_ids,
                ..
            } if !retained_subagent_ids.is_empty()
        )
    });
    let legacy_fallback = (walk.reachable.is_empty() && !retains_calls)
        || history.iter().any(|item| {
            matches!(
                &item.kind,
                HistoryItemKind::AssistantText {
                    retained_subagent_ids,
                    is_compaction_summary: true,
                    ..
                } if retained_subagent_ids.is_empty()
            )
        });
    let generic: Vec<String> = session
        .subagent_task_specs()
        .iter()
        .filter(|(task_id, spec)| {
            if !spec.is_generic() {
                return false;
            }
            let Some(descriptor) = walk.descriptors.get(task_id.as_str()) else {
                return true;
            };
            walk.active_calls.contains(*task_id)
                || descriptor
                    .root_tool_use_id
                    .as_ref()
                    .is_some_and(|root| walk.active_calls.contains(root))
        })
        .map(|(task_id, _)| task_id.clone())
        .collect();
    walk.reach_all(generic);
    if legacy_fallback {
        let legacy: Vec<String> = session
            .subagent_stream_ids()
            .filter(|task_id| !session.subagent_task_specs().contains_key(*task_id))
            .filter(|task_id| {
                let task_id = task_id.as_str();
                !walk
                    .children_by_parent
                    .get(task_id)
                    .is_some_and(|children| children.iter().any(|child| *child != task_id))
            })
            .cloned()
            .collect();
        walk.reach_all(legacy);
    }
    walk.drain();
    walk.reachable
}

/// The tasks reachable from a history: each id joins `pending` exactly when it
/// joins `reachable`, so every stream and tool output is read once.
struct SubagentWalk<'a> {
    session: &'a StoredSession,
    unread: &'a UnreadEdges,
    /// The calls to a container tool the main conversation's record holds,
    /// compacted ones among them.
    containers: HashSet<&'a str>,
    descriptors: HashMap<&'a str, &'a StoredSubagent>,
    children_by_parent: HashMap<&'a str, Vec<&'a str>>,
    children_by_root: HashMap<&'a str, Vec<&'a str>>,
    reachable: HashSet<String>,
    active_calls: HashSet<String>,
    pending: Vec<String>,
}

impl<'a> SubagentWalk<'a> {
    fn new(session: &'a StoredSession, unread: &'a UnreadEdges) -> Self {
        let mut descriptors = HashMap::new();
        let mut children_by_parent: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut children_by_root: HashMap<&str, Vec<&str>> = HashMap::new();
        for subagent in session.subagents() {
            let id = subagent.tool_use_id.as_str();
            descriptors.entry(id).or_insert(subagent);
            if let Some(parent) = &subagent.parent_tool_use_id {
                children_by_parent.entry(parent).or_default().push(id);
            }
            if let Some(root) = &subagent.root_tool_use_id {
                children_by_root.entry(root).or_default().push(id);
            }
        }
        Self {
            session,
            unread,
            containers: container_calls(session.messages()).collect(),
            descriptors,
            children_by_parent,
            children_by_root,
            reachable: HashSet::new(),
            active_calls: HashSet::new(),
            pending: Vec::new(),
        }
    }

    fn reach_all(&mut self, ids: impl IntoIterator<Item = String>) {
        for id in ids {
            if !self.reachable.contains(&id) {
                self.reachable.insert(id.clone());
                self.pending.push(id);
            }
        }
    }

    fn activate_all(&mut self, calls: impl IntoIterator<Item = String>) {
        let mut children = Vec::new();
        for call in calls {
            if self.active_calls.contains(&call) {
                continue;
            }
            for index in [&self.children_by_parent, &self.children_by_root] {
                children.extend(index.get(call.as_str()).into_iter().flatten().copied());
            }
            self.active_calls.insert(call);
        }
        self.reach_all(children.into_iter().map(str::to_owned));
    }

    fn drain(&mut self) {
        let (session, unread) = (self.session, self.unread);
        while let Some(task_id) = self.pending.pop() {
            let mut discovered: Vec<String> = self
                .children_by_parent
                .get(task_id.as_str())
                .into_iter()
                .flatten()
                .map(|child| (*child).to_owned())
                .collect();
            if let Some(state) = session
                .tool_outputs()
                .get(&task_id)
                .and_then(|output| output.state())
            {
                let mut ids = HashSet::new();
                collect_task_metadata_from_value(state, &mut ids);
                discovered.extend(ids);
            }
            if let Some(nested) = session.subagent_messages().get(&task_id) {
                discovered.extend(self.task_ids(nested));
                self.activate_all(crate::history_tool_call_ids(nested));
            } else if let Some(edges) = unread.get(&task_id) {
                discovered.extend(edges.containers.iter().cloned());
                discovered.extend(
                    edges
                        .retained
                        .iter()
                        .filter(|id| self.can_be_task(id))
                        .cloned(),
                );
                self.activate_all(edges.activated().cloned());
            }
            self.reach_all(discovered);
        }
    }

    /// The container calls `items` make, and the calls their compactions
    /// retained that have a subagent stream or record, or that the main
    /// conversation's record shows calling a container. A compaction retains
    /// every call it summarized, and any other is only an active call, whose
    /// output is not searched for task metadata: tasks are found as the
    /// built-in tools record them, in `task` and `batch` outputs, subagent
    /// records and streams. Once compacted, a tool that writes task metadata
    /// into a state of its own, or a container whose call a subagent's
    /// compaction dropped, names no task through its output.
    fn task_ids(&self, items: &[HistoryItem]) -> HashSet<String> {
        let mut ids: HashSet<String> = container_calls(items).map(str::to_owned).collect();
        for item in items {
            if let HistoryItemKind::AssistantText {
                retained_subagent_ids,
                ..
            } = &item.kind
            {
                ids.extend(
                    retained_subagent_ids
                        .iter()
                        .filter(|id| self.can_be_task(id))
                        .cloned(),
                );
            }
        }
        ids
    }

    fn can_be_task(&self, id: &str) -> bool {
        self.containers.contains(id)
            || self.descriptors.contains_key(id)
            || self.session.has_subagent_stream(id)
    }
}

fn container_calls(items: &[HistoryItem]) -> impl Iterator<Item = &str> {
    items.iter().filter_map(|item| match &item.kind {
        HistoryItemKind::ToolCall { call_id, name, .. }
            if crate::tools::is_container_tool(name) =>
        {
            Some(call_id.as_str())
        }
        _ => None,
    })
}

/// The calls `items` make, without the ones their compactions retained.
pub(crate) fn all_tool_call_ids(items: &[HistoryItem]) -> HashSet<String> {
    items
        .iter()
        .filter_map(|item| match &item.kind {
            HistoryItemKind::ToolCall { call_id, .. } => Some(call_id.clone()),
            _ => None,
        })
        .collect()
}

fn collect_task_metadata_from_value(value: &Value, ids: &mut HashSet<String>) {
    match value {
        Value::String(text) => collect_task_metadata(text, ids),
        Value::Array(values) => {
            for value in values {
                collect_task_metadata_from_value(value, ids);
            }
        }
        Value::Object(values) => {
            if let Some(tool) = values.get("tool").and_then(Value::as_str) {
                if tool == crate::tools::TASK_TOOL_NAME {
                    if let Some(invocation_id) = values.get("invocation_id").and_then(Value::as_str)
                    {
                        ids.insert(invocation_id.to_owned());
                    }
                    if let Some(output) = values.get("output").and_then(Value::as_str) {
                        collect_task_metadata(output, ids);
                    }
                }
                return;
            }
            for value in values.values() {
                collect_task_metadata_from_value(value, ids);
            }
        }
        _ => {}
    }
}

fn collect_task_metadata(content: &str, ids: &mut HashSet<String>) {
    for block in content.split(TASK_METADATA_OPEN).skip(1) {
        let Some(metadata) = block.split(TASK_METADATA_CLOSE).next() else {
            continue;
        };
        if let Some(task_id) = metadata
            .lines()
            .find_map(|line| line.trim().strip_prefix(TASK_ID_PREFIX))
        {
            ids.insert(task_id.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_providers::{
        AutopilotMessageKind, AutopilotOrigin, ContentBlock, HookEventOrigin, ImageMediaType,
        Message, PeerMessageOrigin, Role, StandingReminderKind, TaskEventOrigin,
    };
    use caudra_storage::background::{
        BackgroundLookup, JobOwner, StoredTranscript, TaskRecord, TranscriptWrite,
    };
    use caudra_storage::permission_state::PermissionRuleRecord;
    use caudra_storage::sessions::{
        Projected, ProjectedRows, RuntimeRetry, SessionDatabase, SessionRows, StoredMode,
        StoredPeerControls, StoredPlanTarget, StoredSubagent, StoredSubagentOutcome,
    };
    use caudra_storage::thinking::StoredThinking;
    use caudra_storage::tool_outputs::{ToolOutputError, ToolOutputRef, ToolOutputStore};
    use std::path::Path;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::permissions::{PermissionLifetime, PermissionRequest};
    use crate::prompt::{self, HostContract, TODO_LIST_PROMPT};
    use crate::spaces::tests::space;
    use crate::stored_session::open_stored_session_selective_with_cursor;
    use crate::tools::{BATCH_TOOL_NAME, TASK_TOOL_NAME};
    use crate::{SubagentTaskSpec, TaskCard, TextOutput, ToolOutput};

    const MODEL_SPEC: &str = "provider/model";
    const CWD: &str = "/repo";
    const FORK_CWD: &str = "/fork-target";
    const FORK_HISTORY: &str = "history retained without source authority";
    const FORK_REPLY: &str = "the reply the fork keeps";
    const LATER_PROMPT: &str = "the prompt the fork leaves out";
    const STANDING_REMINDER: &str = "<system-reminder>\n# Environment\n</system-reminder>";
    const HOOKS_REMINDER: &str =
        "<system-reminder>\n# Hooks\n\nNo hooks are armed.\n</system-reminder>";
    const SPACE_REMINDER: &str =
        "<system-reminder>\n# Your space\n\nYou work in the space Caudra.\n</system-reminder>\n";
    const TASK_OBSERVATION: &str = "Task done: success.";
    const TASK_REPORT: &str =
        "Task done: success.\n\n# Environment\n\nLinux.\n\n## Hooks\n\nNone fired.";
    const FIRED_HOOK: &str = "nightly";
    const HOOK_FIRE: &str = "fire";
    const PEER_NAME: &str = "reviewer";
    const PEER_MESSAGE: &str = "peer-message";
    const DRAFT_IMAGE: &str = "aGVsbG8=";
    const TURN_TOKENS: u64 = 12;
    const TURN_COST_USD: f64 = 0.75;
    const TURN_DURATION_MS: u64 = 900;
    const SUBAGENT_RUN: &str = "subagent-run";
    const TURN_PROVIDER: &str = "provider";
    const SOURCE_PLAN: &str = "/source/plan.md";
    const FORK_LEVEL: &str = "high";
    const PHRASE_TASK: &str = "happy-cute-tick";
    const TASK_CALL: &str = "task-launch-call";
    const TASK_INVOCATION: &str = "task-runtime-invocation";
    const TASK_EVENT: &str = "task-result-event";
    const TASK_SUCCEEDED: &str = "succeeded";
    const TASK_RUNNING: &str = "running";
    const TASK_INTERRUPTED: &str = "interrupted";
    const LATER_TASK_CALL: &str = "task-later-call";
    const LATER_INVOCATION: &str = "task-later-invocation";
    const TASK_TRANSCRIPT: &str = r#"[{"role":"user","content":"look around"}]"#;
    const LARGE_TASK_RESULT_BYTES: usize = 64 * 1024;
    const COMPLETE_ARTIFACT: &str = "complete artifact";
    const NESTED_ARTIFACT: &str = "nested artifact";
    const OUTPUT_ID: &str = "calm-blue-wren";
    const PROFILE: &str = "review";
    const SPACE: &str = "Caudra";
    const CHOSEN_HANDLE: &str = "peer_ci-watcher";
    const DERIVED_HANDLE: &str = "peer_nightly-triage";

    fn storage(temp: &TempDir) -> StateDir {
        StateDir::from_path(temp.path().join("state"))
    }

    #[test_case("Investigate", &[], "Investigate (fork #1)" ; "a_first_fork_is_number_one")]
    #[test_case(
        "Investigate",
        &["Investigate (fork #2)", "Other (fork #7)"],
        "Investigate (fork #3)" ;
        "the_next_number_after_the_forks_of_its_base_only"
    )]
    #[test_case("Investigate (fork #3)", &[], "Investigate (fork #4)" ; "a_fork_of_a_fork_numbers_on_from_its_own")]
    #[test_case(
        "Investigate (fork #1)",
        &["Investigate (fork #5)"],
        "Investigate (fork #6)" ;
        "a_fork_of_a_fork_counts_its_sources_forks"
    )]
    #[test_case("Plan (fork #x)", &[], "Plan (fork #x) (fork #1)" ; "a_suffix_without_a_number_is_part_of_the_base")]
    fn a_fork_title_numbers_on_from_its_base_titles_forks(
        title: &str,
        siblings: &[&str],
        expected: &str,
    ) {
        assert_eq!(fork_title(title, siblings.iter().copied()), expected);
    }

    fn task_origin() -> TaskEventOrigin {
        TaskEventOrigin {
            task_id: PHRASE_TASK.into(),
            invocation_id: TASK_INVOCATION.into(),
            event_id: TASK_EVENT.into(),
        }
    }

    fn hook_origin() -> HookEventOrigin {
        HookEventOrigin {
            hook: FIRED_HOOK.into(),
            fire_id: HOOK_FIRE.into(),
            seq: 0,
        }
    }

    fn autopilot_origin() -> AutopilotOrigin {
        AutopilotOrigin {
            seq: 0,
            kind: AutopilotMessageKind::Reply,
        }
    }

    fn peer_origin() -> PeerMessageOrigin {
        serde_json::from_value(serde_json::json!({
            "message_id": PEER_MESSAGE,
            "sender_name": PEER_NAME,
            "reply_target": CHOSEN_HANDLE,
            "reply_to": null,
        }))
        .unwrap()
    }

    /// A fork asked during a run drafts the prompt the run started on and cuts before it,
    /// past the standing reminders the run announced after it, and still takes an
    /// observation that started the run, whatever that says.
    #[test_case(Message::observation(STANDING_REMINDER.into()) => (LATER_PROMPT.to_owned(), Some(0)) ; "past_a_reminder")]
    #[test_case(Message::observation(STANDING_REMINDER.replace('\n', "\r\n")) => (LATER_PROMPT.to_owned(), Some(0)) ; "past_a_reminder_from_a_windows_checkout")]
    #[test_case(Message::observation(HOOKS_REMINDER.into()) => (LATER_PROMPT.to_owned(), Some(0)) ; "past_the_hooks")]
    #[test_case(Message::observation(SPACE_REMINDER.into()) => (LATER_PROMPT.to_owned(), Some(0)) ; "past_the_space")]
    #[test_case(Message::standing_reminder(TODO_LIST_PROMPT.into(), StandingReminderKind::OpenTodos) => (LATER_PROMPT.to_owned(), Some(0)) ; "past_the_todo_list_a_compaction_left")]
    #[test_case(Message::observation(TASK_OBSERVATION.into()) => (TASK_OBSERVATION.to_owned(), Some(1)) ; "woken_by_a_task")]
    #[test_case(Message::observation(TASK_REPORT.into()) => (TASK_REPORT.to_owned(), Some(1)) ; "woken_by_a_report_under_a_reminders_headings")]
    #[test_case(Message::task_observation(STANDING_REMINDER.into(), task_origin()) => (STANDING_REMINDER.to_owned(), Some(1)) ; "woken_by_a_task_that_sent_a_reminder")]
    #[test_case(Message::hook_observation(STANDING_REMINDER.into(), hook_origin()) => (STANDING_REMINDER.to_owned(), Some(1)) ; "woken_by_a_hook_that_sent_a_reminder")]
    #[test_case(Message::autopilot_observation(STANDING_REMINDER.into(), autopilot_origin()) => (STANDING_REMINDER.to_owned(), Some(1)) ; "woken_by_autopilot_that_sent_a_reminder")]
    #[test_case(Message::peer_observation(STANDING_REMINDER.into(), peer_origin()) => (STANDING_REMINDER.to_owned(), Some(1)) ; "woken_by_a_peer_that_sent_a_reminder")]
    fn the_running_prompt_is_the_one_the_run_started_on(
        observed: Message,
    ) -> (String, Option<usize>) {
        let items = History::new(vec![Message::user(LATER_PROMPT.into()), observed]).into_items();

        let running = running_prompt(&items).unwrap();
        let cut = items
            .iter()
            .position(|item| item.group_id == running.message);
        (running.text, cut)
    }

    /// The space and the hooks build theirs in code.
    #[test]
    fn every_reminder_text_is_told_from_a_prompt() {
        for reminder in [
            prompt::ENVIRONMENT_PROMPT,
            prompt::INSTRUCTIONS_CHANGED_PROMPT,
            prompt::INSTRUCTIONS_APPEARED_PROMPT,
            prompt::INSTRUCTIONS_RESTORED_PROMPT,
            prompt::INSTRUCTIONS_CUSTOM_PROMPT,
            prompt::MEMORY_UPDATED_PROMPT,
            prompt::MEMORY_REFRESHED_PROMPT,
            prompt::MEMORY_UNAVAILABLE_PROMPT,
            prompt::CONFIGURATION_CHANGED_PROMPT,
            prompt::CONFIGURATION_RESTORED_PROMPT,
            prompt::AUTOPILOT_ENGAGED_PROMPT,
            prompt::AUTOPILOT_ENDED_PROMPT,
            prompt::MODEL_FAVORITES_PROMPT,
            prompt::MODEL_FAVORITES_WITHDRAWN_PROMPT,
            prompt::MCP_SERVERS_PROMPT,
            prompt::MCP_SERVERS_WITHDRAWN_PROMPT,
            prompt::BUILD_PROMPT,
            prompt::PLAN_PROMPT,
            HostContract::Plan.text(),
            HostContract::Build.text(),
            HostContract::Background.text(),
            HostContract::Aside.text(),
            HostContract::Incognito.text(),
        ] {
            assert!(standing_reminder(reminder), "{reminder}");
        }
    }

    fn history_messages(items: Vec<HistoryItem>) -> Vec<Message> {
        History::restored(items).unwrap().into_vec()
    }

    fn tool_call(id: &str, name: &str) -> Vec<HistoryItem> {
        History::new(vec![Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(id, name, serde_json::json!({}))],
            ..Default::default()
        }])
        .into_items()
    }

    fn target(id: &SessionRef) -> ForkTarget<'_> {
        ForkTarget {
            id,
            cwd: FORK_CWD,
            permission_mode: None,
            start: ForkStart::default(),
        }
    }

    fn stored_structured_rule() -> PermissionRuleRecord {
        let request = PermissionRequest::from_legacy(
            "stored-structured".into(),
            caudra_config::ToolKey::native("bash"),
            vec!["cargo test".into()],
            serde_json::json!({"command": "cargo test"}),
            Path::new(CWD),
            false,
        );
        PermissionRuleRecord::conversation(
            request
                .option_rule("allow_exact", PermissionLifetime::Conversation)
                .unwrap(),
        )
        .unwrap()
    }

    fn task_record() -> TaskRecord {
        TaskRecord {
            payload: Default::default(),
            owner: Default::default(),
            created_at: 0,
            updated_at: 0,
            sequence: 1,
            task_id: PHRASE_TASK.into(),
            invocation_id: TASK_INVOCATION.into(),
            root_call_id: TASK_CALL.into(),
            generation: 1,
            state: TASK_SUCCEEDED.into(),
            background: true,
            receipt_accepted: true,
            mode: "build".into(),
            request: serde_json::json!({"call_id": TASK_CALL, "label": PHRASE_TASK}),
            outcome: Some(serde_json::json!({
                "task_id": PHRASE_TASK, "mode": "build", "success": true, "cancelled": false,
                "output": Value::Null, "error": null, "tokens_used": 0, "duration_ms": 0
            })),
            output_ref: None,
            spec: Value::Null,
            events: Vec::new(),
        }
    }

    fn generic_subagent(id: &str, root: &str) -> StoredSubagent {
        StoredSubagent {
            tool_use_id: id.into(),
            parent_tool_use_id: Some(id.into()),
            root_tool_use_id: Some(root.into()),
            name: id.into(),
            model: None,
            thinking: None,
            fast: false,
            outcome: StoredSubagentOutcome::Unknown,
        }
    }

    #[test]
    fn batch_state_accepts_task_metadata_only_from_task_children() {
        let metadata =
            |task_id: &str| format!("<task_metadata>\ntask_id: {task_id}\n</task_metadata>");
        let mut ids = HashSet::new();

        collect_task_metadata_from_value(
            &serde_json::json!([
                { "tool": "task", "output": metadata("real-task") },
                { "tool": "bash", "output": metadata("forged-task") },
            ]),
            &mut ids,
        );

        assert!(ids.contains("real-task"));
        assert!(!ids.contains("forged-task"));
    }

    #[test]
    fn reachability_follows_nested_generic_session_parents() {
        let main = tool_call("generic-root", "custom_session_tool");
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.replace_messages(main.clone());
        session.set_subagent_history(
            "generic-root".into(),
            tool_call("generic-nested", "custom_session_tool"),
            Some(SubagentTaskSpec::generic()),
        );
        session.set_subagent_history(
            "generic-nested".into(),
            Vec::new(),
            Some(SubagentTaskSpec::generic()),
        );
        session.set_subagents(vec![
            generic_subagent("generic-root", "generic-root"),
            generic_subagent("generic-nested", "generic-root"),
        ]);

        let reachable = reachable_subagent_ids(&main, &session);

        assert!(reachable.contains("generic-root"));
        assert!(reachable.contains("generic-nested"));
    }

    type ReachabilityCase = (Vec<HistoryItem>, StoredSession, &'static [&'static str]);

    fn call(id: &str, name: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(id, name, serde_json::json!({}))],
            ..Default::default()
        }
    }

    fn summary(retained: Vec<String>) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "summary".into(),
            }],
            retained_subagent_ids: retained,
            is_compaction_summary: true,
            ..Default::default()
        }
    }

    fn subagent(id: &str, parent: Option<&str>, root: Option<&str>) -> StoredSubagent {
        StoredSubagent {
            parent_tool_use_id: parent.map(Into::into),
            root_tool_use_id: root.map(Into::into),
            ..generic_subagent(id, id)
        }
    }

    fn stream(session: &mut StoredSession, id: &str, calls: &[(&str, &str)], spec: bool) {
        let messages = calls.iter().map(|(id, name)| call(id, name)).collect();
        session.set_subagent_history(
            id.into(),
            History::new(messages).into_items(),
            spec.then(StoredSubagentTaskSpec::default),
        );
    }

    fn retained_streams_and_their_nested_tasks() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        stream(&mut session, "task-a", &[("task-b", "batch")], true);
        stream(&mut session, "task-b", &[], true);
        stream(&mut session, "task-other", &[], true);
        let main = History::new(vec![summary(vec!["task-a".into()])]).into_items();
        (main, session, &["task-a", "task-b"])
    }

    fn descriptors_under_an_active_call() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.set_subagents(vec![
            subagent("child", Some("custom-call"), None),
            subagent("grandchild", Some("child"), None),
            subagent("stranger", Some("elsewhere"), None),
        ]);
        let main = History::new(vec![call("custom-call", "custom_session_tool")]).into_items();
        (main, session, &["child", "grandchild"])
    }

    fn roots_count_only_as_active_calls() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.set_subagents(vec![
            subagent("rooted", None, Some("root-call")),
            subagent("child", Some("root-call"), None),
            subagent("rooted-in-a-child", None, Some("child")),
        ]);
        let main = History::new(vec![call("root-call", "custom_session_tool")]).into_items();
        (main, session, &["rooted", "child"])
    }

    fn tasks_named_in_task_output_metadata() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.insert_tool_output(
            "batch-call".into(),
            ToolOutput::Plain(TextOutput {
                text: String::new(),
                instructions: None,
                state: Some(serde_json::json!([{
                    "tool": TASK_TOOL_NAME,
                    "invocation_id": "invocation",
                    "output": "<task_metadata>\ntask_id: meta-task\n</task_metadata>",
                }])),
                lua_provenance: None,
            }),
        );
        stream(
            &mut session,
            "meta-task",
            &[("deep-task", TASK_TOOL_NAME)],
            true,
        );
        let main = History::new(vec![call("batch-call", "batch")]).into_items();
        (
            main,
            session,
            &["batch-call", "invocation", "meta-task", "deep-task"],
        )
    }

    fn generic_specs_in_the_second_pass() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        for (id, nested) in [
            ("generic-lone", "after-pass"),
            ("generic-stale", "stale-nested"),
        ] {
            session.set_subagent_history(
                id.into(),
                History::new(vec![call(nested, TASK_TOOL_NAME)]).into_items(),
                Some(SubagentTaskSpec::generic()),
            );
        }
        session.set_subagents(vec![subagent("generic-stale", None, Some("gone"))]);
        let main = History::new(vec![call("custom-call", "custom_session_tool")]).into_items();
        (main, session, &["generic-lone", "after-pass"])
    }

    fn legacy_streams_without_specs() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        stream(
            &mut session,
            "legacy",
            &[("legacy-nested", TASK_TOOL_NAME)],
            false,
        );
        stream(&mut session, "legacy-parent", &[], false);
        stream(&mut session, "specified", &[], true);
        session.set_subagents(vec![subagent("legacy-child", Some("legacy-parent"), None)]);
        let main = History::new(vec![summary(Vec::new())]).into_items();
        (main, session, &["legacy", "legacy-nested"])
    }

    fn metadata_output(task_id: &str) -> ToolOutput {
        ToolOutput::Plain(TextOutput {
            text: String::new(),
            instructions: None,
            state: Some(serde_json::json!([{
                "tool": TASK_TOOL_NAME,
                "output": format!("{TASK_METADATA_OPEN}\n{TASK_ID_PREFIX}{task_id}\n{TASK_METADATA_CLOSE}"),
            }])),
            lua_provenance: None,
        })
    }

    fn retained_calls_of_other_tools() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.insert_tool_output("shell-call".into(), metadata_output("stray-task"));
        stream(&mut session, "stray-task", &[], true);
        stream(&mut session, "task-a", &[], true);
        let main =
            History::new(vec![summary(vec!["shell-call".into(), "task-a".into()])]).into_items();
        (main, session, &["task-a"])
    }

    fn a_task_under_a_retained_container() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.replace_messages(tool_call("batch-call", BATCH_TOOL_NAME));
        session.insert_tool_output("batch-call".into(), metadata_output("meta-task"));
        stream(&mut session, "meta-task", &[], true);
        let main = History::new(vec![summary(vec!["batch-call".into()])]).into_items();
        (main, session, &["batch-call", "meta-task"])
    }

    fn a_descriptor_under_a_root_a_task_retained() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        session.set_subagent_history(
            "task-a".into(),
            History::new(vec![summary(vec!["custom-root".into()])]).into_items(),
            Some(StoredSubagentTaskSpec::default()),
        );
        session.set_subagents(vec![
            subagent("child", Some("custom-root"), None),
            subagent("rooted", None, Some("custom-root")),
        ]);
        let main = History::new(vec![call("task-a", TASK_TOOL_NAME)]).into_items();
        (main, session, &["task-a", "child", "rooted"])
    }

    fn retained_calls_keep_legacy_streams_unreached() -> ReachabilityCase {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        stream(&mut session, "legacy", &[], false);
        let main = History::new(vec![summary(vec!["shell-call".into()])]).into_items();
        (main, session, &[])
    }

    #[test_case(retained_streams_and_their_nested_tasks; "retained_streams_and_their_nested_tasks")]
    #[test_case(descriptors_under_an_active_call; "descriptors_under_an_active_call")]
    #[test_case(roots_count_only_as_active_calls; "roots_count_only_as_active_calls")]
    #[test_case(tasks_named_in_task_output_metadata; "tasks_named_in_task_output_metadata")]
    #[test_case(generic_specs_in_the_second_pass; "generic_specs_in_the_second_pass")]
    #[test_case(legacy_streams_without_specs; "legacy_streams_without_specs")]
    #[test_case(retained_calls_of_other_tools; "retained_calls_of_other_tools")]
    #[test_case(a_task_under_a_retained_container; "a_task_under_a_retained_container")]
    #[test_case(a_descriptor_under_a_root_a_task_retained; "a_descriptor_under_a_root_a_task_retained")]
    #[test_case(retained_calls_keep_legacy_streams_unreached; "retained_calls_keep_legacy_streams_unreached")]
    fn reachability_reaches(case: fn() -> ReachabilityCase) {
        let (main, session, expected) = case();
        let expected: HashSet<String> = expected.iter().map(|id| (*id).to_owned()).collect();

        assert_eq!(reachable_subagent_ids(&main, &session), expected);
        assert_eq!(
            reachable_unread(&main, session),
            expected,
            "{UNREAD_REACHES_ALIKE}"
        );
    }

    const UNREAD_REACHES_ALIKE: &str =
        "a session opened with its subagent streams unread must reach what a full read reaches";
    const FACTS_REACH_ALIKE: &str =
        "a session must reach the same whether its record keeps stream facts or not";

    /// What `main` reaches in `session` once stored and opened with every subagent stream left
    /// unread, the same with the stored stream facts as without them.
    fn reachable_unread(main: &[HistoryItem], mut session: StoredSession) -> HashSet<String> {
        let temp = TempDir::new().unwrap();
        let dir = storage(&temp);
        session.save(&dir).unwrap();
        let (with_facts, unfilled) = reachable_opened(main, session.id, &dir);
        assert!(!unfilled, "{FACTS_REACH_ALIKE}");
        #[cfg(debug_assertions)]
        {
            SessionDatabase::open(&dir)
                .unwrap()
                .forget_projections(session.id)
                .unwrap();
            let (without_facts, _) = reachable_opened(main, session.id, &dir);
            assert_eq!(without_facts, with_facts, "{FACTS_REACH_ALIKE}");
        }
        with_facts
    }

    /// What `main` reaches in session `id` opened with every stream unread,
    /// and whether the record lacked facts.
    fn reachable_opened(
        main: &[HistoryItem],
        id: SessionId,
        dir: &StateDir,
    ) -> (HashSet<String>, bool) {
        let Projected {
            session: opened,
            projections: unread,
            unfilled,
            ..
        } = open_stored_session_selective_with_cursor(id, dir, |opened, unread| {
            let ids = reachable_subagent_ids_with_unread(main, opened, unread);
            let calls = crate::history_tool_call_ids(main)
                .into_iter()
                .chain(ids.clone());
            ProjectedRows {
                rows: SessionRows {
                    calls: calls.collect(),
                    streams: Vec::new(),
                },
                projected: ids.into_iter().collect(),
            }
        })
        .unwrap();
        assert!(
            opened
                .subagent_messages()
                .values()
                .all(|items| items.is_empty())
        );
        (
            reachable_subagent_ids_with_unread(main, &opened, &unread),
            unfilled,
        )
    }

    #[test]
    fn reachability_stays_linear_in_retained_ids() {
        const RETAINED: usize = 200_000;
        const CHAIN: usize = 100;
        let chain = |index: usize| format!("chain-{index}");
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        for index in 0..CHAIN {
            let next = chain(index + 1);
            stream(
                &mut session,
                &chain(index),
                &[(&next, TASK_TOOL_NAME)],
                true,
            );
        }
        let retained = (0..RETAINED)
            .map(|index| format!("retained-{index}"))
            .chain(iter::once(chain(0)))
            .collect();
        let main = History::new(vec![summary(retained)]).into_items();

        assert_eq!(reachable_subagent_ids(&main, &session).len(), CHAIN + 1);
    }

    #[test]
    fn a_task_under_a_retained_container_keeps_its_selected_version() {
        const VERSION: &str = "meta-version";
        const VERSION_CALL: &str = "version-call";
        let (main, mut session, _) = a_task_under_a_retained_container();
        session.set_subagents(vec![subagent("meta-task", Some(VERSION), None)]);
        stream(&mut session, VERSION, &[(VERSION_CALL, "shell")], false);

        let tasks = ReachableTasks::of(&main, &session);

        assert_eq!(
            tasks.versions.get("meta-task").map(String::as_str),
            Some(VERSION)
        );
        let histories: HashMap<&String, &Arc<Vec<HistoryItem>>> =
            tasks.histories(&session).collect();
        assert_eq!(
            histories
                .get(&"meta-task".to_owned())
                .map(|items| all_tool_call_ids(items)),
            Some(HashSet::from([VERSION_CALL.to_owned()]))
        );
    }

    #[test]
    fn reachability_excludes_other_branches_and_includes_nested_tasks() {
        let mut session = StoredSession::new(MODEL_SPEC, CWD);
        let main = tool_call("task-live", TASK_TOOL_NAME);
        session.set_subagent_history(
            "task-live".into(),
            tool_call("task-nested", TASK_TOOL_NAME),
            Some(StoredSubagentTaskSpec::default()),
        );
        for task in ["task-nested", "task-other-branch"] {
            session.set_subagent_history(
                task.into(),
                Vec::new(),
                Some(StoredSubagentTaskSpec::default()),
            );
        }
        let expected = HashSet::from(["task-live".into(), "task-nested".into()]);

        assert_eq!(reachable_subagent_ids(&main, &session), expected);

        let compacted = History::new(vec![Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "summary".into(),
            }],
            retained_subagent_ids: vec!["task-live".into()],
            is_compaction_summary: true,
            ..Default::default()
        }])
        .into_items();
        assert_eq!(reachable_subagent_ids(&compacted, &session), expected);
    }

    #[test_case(1; "single_observation")]
    #[test_case(3; "repeated_observations_and_refs")]
    fn retained_output_refs_are_listed_once_across_history_kinds(copies: usize) {
        let reference = ToolOutputRef {
            id: OUTPUT_ID.parse().unwrap(),
            byte_count: COMPLETE_ARTIFACT.len(),
            line_count: 1,
        };
        let mut observation = Message::observation(FORK_HISTORY.into());
        observation.retained_output_refs = vec![reference.clone(); copies];
        let mut messages = vec![observation; copies];
        messages.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: COMPLETE_ARTIFACT.into(),
            }],
            retained_output_refs: vec![reference.clone()],
            ..Default::default()
        });
        let items = History::new(messages).into_items();

        assert_eq!(history_output_ids([items.as_slice()]), [reference.id]);
    }

    #[test]
    fn fork_rebases_item_identity_without_changing_provider_content() {
        let items = History::new(vec![
            Message::user("hello".into()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Text {
                        text: "first".into(),
                    },
                    ContentBlock::Text {
                        text: "second".into(),
                    },
                ],
                ..Default::default()
            },
        ])
        .into_items();
        let original_ids: Vec<_> = items.iter().map(|item| item.id).collect();
        let expected = serde_json::to_value(history_messages(items.clone())).unwrap();

        let forked = rebase_history(items).unwrap();

        assert!(forked.iter().all(|item| !original_ids.contains(&item.id)));
        assert_eq!(
            serde_json::to_value(history_messages(forked)).unwrap(),
            expected
        );
    }

    #[test]
    fn fork_copies_main_and_subagent_output_refs_to_target_session() {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let store = ToolOutputStore::new(storage.clone());
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.save(&storage).unwrap();
        let target_id = SessionRef::generate();
        let output_ref = store.put(source.id, COMPLETE_ARTIFACT).unwrap();
        let retained_ref = store.put(source.id, NESTED_ARTIFACT).unwrap();
        let history = rebase_history(
            History::new(vec![
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::tool_use(
                        "call-1",
                        "bash",
                        serde_json::json!({}),
                    )],
                    ..Default::default()
                },
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: "call-1".into(),
                        content: "preview".into(),
                        is_error: false,
                        output_ref: Some(output_ref.clone()),
                    }],
                    ..Default::default()
                },
            ])
            .into_items(),
        )
        .unwrap();
        let compacted = rebase_history(
            History::new(vec![Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: format!("retained output ID: {}", retained_ref.id),
                }],
                retained_output_refs: vec![retained_ref.clone()],
                ..Default::default()
            }])
            .into_items(),
        )
        .unwrap();

        save_fork(
            &storage,
            &source,
            &target(&target_id),
            &history,
            HashMap::from([(PHRASE_TASK.into(), compacted)]),
            HashMap::new(),
            &HashSet::new(),
        )
        .unwrap();

        assert_eq!(
            store
                .load_text(target_id.id(), output_ref.id.clone())
                .unwrap(),
            COMPLETE_ARTIFACT
        );
        assert_eq!(
            store.load_text(target_id.id(), retained_ref.id).unwrap(),
            NESTED_ARTIFACT
        );
        assert!(history.iter().any(|item| matches!(
            &item.kind,
            HistoryItemKind::ToolResult {
                output_ref: Some(reference),
                ..
            } if reference == &output_ref
        )));
    }

    #[test]
    fn fork_copies_task_notice_output_without_a_retrieval_call() {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let store = ToolOutputStore::new(storage.clone());
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.save(&storage).unwrap();
        let target_id = SessionRef::generate();
        let complete = "x".repeat(LARGE_TASK_RESULT_BYTES);
        let reference = store.put(source.id, &complete).unwrap();
        let origin = task_origin();
        let mut notice = Message::task_observation(
            format!("Task {PHRASE_TASK}: success.\n\n[truncated]"),
            origin.clone(),
        );
        notice.retained_output_refs.push(reference.clone());
        let items = History::new(vec![notice]).into_items();
        let restored = serde_json::from_value(serde_json::to_value(items).unwrap()).unwrap();
        let forked = rebase_history(restored).unwrap();

        save_fork(
            &storage,
            &source,
            &target(&target_id),
            &forked,
            HashMap::new(),
            HashMap::new(),
            &HashSet::new(),
        )
        .unwrap();

        assert_eq!(
            store
                .load_text(target_id.id(), reference.id.clone())
                .unwrap(),
            complete
        );
        let messages = history_messages(forked);
        assert_eq!(messages[0].task_event.as_ref(), Some(&origin));
        assert_eq!(messages[0].retained_output_refs, [reference]);
    }

    #[test]
    fn fork_missing_a_referenced_output_leaves_no_fork() {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let store = ToolOutputStore::new(storage.clone());
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.save(&storage).unwrap();
        let target_id = SessionRef::generate();
        let kept = store.put(source.id, COMPLETE_ARTIFACT).unwrap();
        let gone = store.put(source.id, NESTED_ARTIFACT).unwrap();
        store.delete(source.id, &gone.id).unwrap();
        let mut message = Message::user(FORK_HISTORY.into());
        message.retained_output_refs = vec![kept.clone(), gone];
        let history = History::new(vec![message]).into_items();

        let result = save_fork(
            &storage,
            &source,
            &target(&target_id),
            &history,
            HashMap::new(),
            HashMap::new(),
            &HashSet::new(),
        );

        assert!(matches!(result, Err(SessionForkError::Save { .. })));
        assert!(ensure_fork_target_available(&storage, &target_id).is_ok());
        assert!(matches!(
            store.load_text(target_id.id(), kept.id),
            Err(ToolOutputError::NotFound { .. })
        ));
    }

    #[test_case(false, false; "direct")]
    #[test_case(true, false; "batch")]
    #[test_case(false, true; "direct_adopted_with_revised_arguments")]
    fn fork_preserves_selected_task_version_stream(batch: bool, revised: bool) {
        const ROOT_CALL: &str = "root-launch";
        const SELECTED: &str = "selected earlier history";
        const LATEST: &str = "latest must not replace selected";
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        let target_id = SessionRef::generate();
        let output = ToolOutput::Tasks(vec![TaskCard::from(&task_record())]);
        let output = if batch {
            serde_json::from_value(serde_json::json!({"Batch": {
                "entries": [{"tool": "task", "summary": PHRASE_TASK, "status": "Success", "output": output}],
                "text": ""
            }})).unwrap()
        } else {
            output
        };
        source.insert_tool_output(ROOT_CALL.into(), output);
        source.amend_tool_record(ROOT_CALL, |record| record.adopt(revised));
        source.set_subagent_history(
            PHRASE_TASK.into(),
            History::new(vec![Message::user(LATEST.into())]).into_items(),
            Some(StoredSubagentTaskSpec::default()),
        );
        let selected = History::new(vec![Message::user(SELECTED.into())]).into_items();
        source.set_subagent_history(
            TASK_CALL.into(),
            selected.clone(),
            Some(StoredSubagentTaskSpec::version()),
        );
        let history = tool_call(ROOT_CALL, if batch { "batch" } else { TASK_TOOL_NAME });

        save_fork(
            &storage,
            &source,
            &target(&target_id),
            &history,
            HashMap::from([(PHRASE_TASK.into(), selected.clone())]),
            HashMap::new(),
            &HashSet::new(),
        )
        .unwrap();

        let restored = crate::load_stored_session(target_id.id(), &storage).unwrap();
        let versions = active_task_history_versions_with_outputs(restored.messages(), |call_id| {
            restored.tool_outputs().get(call_id).map(Arc::as_ref)
        });
        assert_eq!(versions[PHRASE_TASK], TASK_CALL);
        assert_eq!(restored.tool_records(), source.tool_records());
        assert_eq!(restored.subagent_messages()[TASK_CALL].as_ref(), &selected);
        assert!(restored.subagent_task_specs()[TASK_CALL].is_version());
        assert_eq!(
            restored.subagent_messages()[PHRASE_TASK].as_ref(),
            &selected
        );
    }

    #[test]
    fn saved_fork_restores_rebased_subagent_history_and_rejects_collision() {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.meta.system_prompt_profile = Some(PROFILE.into());
        source.meta.structured_permission_rules = vec![stored_structured_rule()];
        source.meta.permission_mode = Some(PermissionMode::Yolo);
        source.meta.plan_target = Some(StoredPlanTarget::LocalPath {
            path: SOURCE_PLAN.into(),
        });
        let target_id = SessionRef::generate();
        let history = History::new(vec![
            Message::user("main".into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::tool_use(
                    "batch-call",
                    "batch",
                    serde_json::json!({}),
                )],
                ..Default::default()
            },
        ])
        .into_items();
        let subagent = History::new(vec![Message::user("nested".into())]).into_items();
        source.insert_tool_output(
            "batch-call".into(),
            ToolOutput::Plain(TextOutput {
                text: "batch output".into(),
                instructions: None,
                state: Some(serde_json::json!([])),
                lua_provenance: None,
            }),
        );

        save_fork(
            &storage,
            &source,
            &target(&target_id),
            &history,
            HashMap::from([("task-1".into(), subagent.clone())]),
            HashMap::new(),
            &HashSet::new(),
        )
        .unwrap();

        let loaded = crate::load_stored_session(target_id.id(), &storage).unwrap();
        assert_eq!(loaded.messages(), history);
        assert_eq!(loaded.subagent_messages()["task-1"].as_ref(), &subagent);
        assert!(loaded.tool_outputs().contains_key("batch-call"));
        assert!(loaded.meta.structured_permission_rules.is_empty());
        assert_eq!(loaded.meta.permission_mode, None);
        assert_eq!(loaded.cwd, FORK_CWD);
        assert!(loaded.meta.plan_target.is_none());
        assert!(loaded.meta.pending_revert.is_none());
        assert_eq!(loaded.meta.system_prompt_profile.as_deref(), Some(PROFILE));
        assert!(matches!(
            ensure_fork_target_available(&storage, &target_id),
            Err(SessionForkError::TargetExists(_))
        ));
        assert!(ensure_fork_target_available(&storage, &SessionRef::generate()).is_ok());
    }

    #[test]
    fn fork_rebinds_without_source_grants_or_plan() {
        let directory = TempDir::new().unwrap();
        let storage = storage(&directory);
        let mut source = StoredSession::new(MODEL_SPEC, "/source");
        source.meta.structured_permission_rules = vec![stored_structured_rule()];
        source.meta.permission_mode = Some(PermissionMode::Yolo);
        source.meta.mode = Some(StoredMode::Plan);
        source.meta.thinking = Some(StoredThinking::Effort {
            level: FORK_LEVEL.into(),
        });
        source.meta.fast = true;
        source.meta.plan_path = Some(SOURCE_PLAN.into());
        source.meta.plan_target = Some(StoredPlanTarget::LocalPath {
            path: SOURCE_PLAN.into(),
        });
        source
            .replace_messages(History::new(vec![Message::user(FORK_HISTORY.into())]).into_items());
        let target_id = SessionRef::generate();

        let history = fork_stored_session(
            &storage,
            &source,
            ForkTarget {
                id: &target_id,
                cwd: directory.path().to_str().unwrap(),
                permission_mode: None,
                start: ForkStart::default(),
            },
        )
        .unwrap();

        let fork = crate::open_stored_session(target_id.id(), &storage).unwrap();
        assert_ne!(fork.workspace_binding(), source.workspace_binding());
        assert!(fork.meta.structured_permission_rules.is_empty());
        assert_eq!(fork.meta.permission_mode, None);
        assert_eq!(fork.meta.plan_target, None);
        assert_eq!(fork.meta.plan_path, None);
        assert_ne!(fork.meta.mode, Some(StoredMode::Plan));
        assert_eq!(fork.meta.thinking, source.meta.thinking);
        assert!(fork.meta.fast);
        assert_eq!(fork.messages(), history);
        assert_eq!(
            serde_json::to_value(history_messages(history)).unwrap(),
            serde_json::to_value([Message::user(FORK_HISTORY.into())]).unwrap()
        );
    }

    /// A fork stores none of its source's messaging names, so it takes one from its own title.
    #[test]
    fn fork_drops_the_derived_name() {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.meta.peer_controls = Some(StoredPeerControls {
            handle: Some(CHOSEN_HANDLE.into()),
            derived_handle: Some(DERIVED_HANDLE.into()),
            ..StoredPeerControls::default()
        });
        source
            .replace_messages(History::new(vec![Message::user(FORK_HISTORY.into())]).into_items());
        source.save(&storage).unwrap();
        let target_id = SessionRef::generate();

        fork_stored_session(&storage, &source, target(&target_id)).unwrap();

        let fork = crate::open_stored_session(target_id.id(), &storage).unwrap();
        assert_eq!(fork.meta.peer_controls, None);
    }

    #[test]
    fn a_fork_works_in_the_space_of_its_source() {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let space = space(&storage, SPACE);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.set_space(Some(space));
        source
            .replace_messages(History::new(vec![Message::user(FORK_HISTORY.into())]).into_items());
        source.save(&storage).unwrap();
        source.set_space(None);
        let target_id = SessionRef::generate();

        fork_stored_session(&storage, &source, target(&target_id)).unwrap();

        let fork = crate::open_stored_session(target_id.id(), &storage).unwrap();
        assert_eq!(fork.space(), Some(space));
    }

    #[test_case(None; "mode_left_to_the_front_end")]
    #[test_case(Some(PermissionMode::Auto); "mode_carried")]
    fn fork_copies_the_active_branch_and_leaves_the_source_alone(mode: Option<PermissionMode>) {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.meta.structured_permission_rules = vec![stored_structured_rule()];
        source
            .replace_messages(History::new(vec![Message::user(FORK_HISTORY.into())]).into_items());
        source.save(&storage).unwrap();
        let target_id = SessionRef::generate();

        fork_stored_session(
            &storage,
            &source,
            ForkTarget {
                permission_mode: mode.clone(),
                ..target(&target_id)
            },
        )
        .unwrap();

        let fork = crate::open_stored_session(target_id.id(), &storage).unwrap();
        let reloaded = crate::open_stored_session(source.id, &storage).unwrap();
        assert_ne!(fork.id, source.id);
        assert_eq!(fork.meta.permission_mode, mode);
        assert!(fork.meta.structured_permission_rules.is_empty());
        assert_eq!(
            serde_json::to_value(history_messages(fork.messages().to_vec())).unwrap(),
            serde_json::to_value(history_messages(source.messages().to_vec())).unwrap()
        );
        assert_eq!(reloaded.messages(), source.messages());
        assert_eq!(reloaded.title, source.title);
        assert_eq!(reloaded.meta.structured_permission_rules.len(), 1);
    }

    #[test_case(true; "before_a_prompt_of_the_conversation")]
    #[test_case(false; "before_no_prompt_of_the_conversation")]
    fn a_fork_before_a_prompt_keeps_only_what_came_before_it(known: bool) {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let kept = vec![
            Message::user(FORK_HISTORY.into()),
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: FORK_REPLY.into(),
                }],
                ..Default::default()
            },
        ];
        let image = ImageSource::new(ImageMediaType::Png, Arc::from(DRAFT_IMAGE));
        let later_prompt = Message::user_with_images(LATER_PROMPT.into(), vec![image.clone()]);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.replace_messages(
            History::new([kept.clone(), vec![later_prompt]].concat()).into_items(),
        );
        let later = source.messages().last().unwrap().group_id;
        let message = if known { later } else { MessageId::generate() };
        let target_id = SessionRef::generate();

        let result = fork_stored_session_at(
            &storage,
            &source,
            target(&target_id),
            &HistoryAnchor::Prompt { message },
        );

        let fork = crate::open_stored_session(target_id.id(), &storage);
        if known {
            result.unwrap();
            let fork = fork.unwrap();
            assert_eq!(
                serde_json::to_value(history_messages(fork.messages().to_vec())).unwrap(),
                serde_json::to_value(kept).unwrap()
            );
            assert_eq!(fork.meta.input_draft.as_deref(), Some(LATER_PROMPT));
            assert_eq!(fork.meta.input_draft_images, [StoredImage::from(&image)]);
        } else {
            assert!(matches!(result, Err(SessionForkError::UnknownPrompt(id)) if id == message));
            assert!(fork.is_err());
        }
    }

    fn turn_spend(cost_usd: Option<f64>) -> TurnTotals {
        TurnTotals {
            input_tokens: TURN_TOKENS,
            output_tokens: TURN_TOKENS,
            cache_creation_input_tokens: TURN_TOKENS,
            cache_read_input_tokens: TURN_TOKENS,
            cost_usd,
            model: MODEL_SPEC.into(),
            provider: TURN_PROVIDER.into(),
            duration_ms: Some(TURN_DURATION_MS),
        }
    }

    /// A fork keeps the totals of the turns it copies, under the prompts it
    /// copies them as, and none of the turn it leaves behind or of any
    /// subagent run, whose tasks stay with the source.
    #[test_case(false; "rebased")]
    #[test_case(true; "keeping_item_ids")]
    fn a_fork_keeps_the_totals_of_the_turns_it_copies(keeps_item_ids: bool) {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.replace_messages(
            History::new(vec![
                Message::user(FORK_HISTORY.into()),
                Message::user(LATER_PROMPT.into()),
            ])
            .into_items(),
        );
        let [copied, later] = prompt_groups(source.messages())[..] else {
            panic!("the source holds two prompts");
        };
        source.set_turn_totals(copied, turn_spend(Some(TURN_COST_USD)));
        source.set_turn_totals(later, turn_spend(None));
        source.add_subagent_turn_request(SUBAGENT_RUN, MessageId::generate(), turn_spend(None));
        let target_id = SessionRef::generate();

        fork_stored_session_at(
            &storage,
            &source,
            ForkTarget {
                start: ForkStart {
                    keeps_item_ids,
                    ..ForkStart::default()
                },
                ..target(&target_id)
            },
            &HistoryAnchor::Prompt { message: later },
        )
        .unwrap();

        let fork = crate::open_stored_session(target_id.id(), &storage).unwrap();
        let [prompt] = prompt_groups(fork.messages())[..] else {
            panic!("the fork holds the prompt before the one it was forked at");
        };
        assert_eq!(
            fork.turn_totals(),
            &HashMap::from([(prompt, turn_spend(Some(TURN_COST_USD)))])
        );
        assert!(fork.subagent_turn_totals().is_empty());
        assert_eq!(prompt == copied, keeps_item_ids);
    }

    #[test]
    fn a_session_cannot_be_forked_onto_itself() {
        let temp = TempDir::new().unwrap();
        let source = StoredSession::new(MODEL_SPEC, CWD);
        let same = SessionRef::from(source.id);

        let result = fork_stored_session(&storage(&temp), &source, target(&same));

        assert!(matches!(result, Err(SessionForkError::SameSession(_))));
    }

    /// A fork answers for the task runs its history keeps, under the call ids
    /// that history holds, and for none past the point it was forked at. One
    /// still running goes on in its source only.
    #[test_case(false, TASK_SUCCEEDED; "rebased")]
    #[test_case(true, TASK_SUCCEEDED; "keeping_item_ids")]
    #[test_case(false, TASK_RUNNING; "running_at_fork_time")]
    fn a_fork_keeps_the_records_and_transcripts_of_the_task_runs_it_keeps(
        keeps_item_ids: bool,
        state: &str,
    ) {
        let temp = TempDir::new().unwrap();
        let storage = storage(&temp);
        let mut source = StoredSession::new(MODEL_SPEC, CWD);
        source.replace_messages(
            History::new(vec![
                Message::user(FORK_HISTORY.into()),
                call(TASK_CALL, TASK_TOOL_NAME),
                Message::user(LATER_PROMPT.into()),
                call(LATER_TASK_CALL, TASK_TOOL_NAME),
            ])
            .into_items(),
        );
        source.set_subagents(vec![subagent(
            PHRASE_TASK,
            Some(TASK_CALL),
            Some(TASK_CALL),
        )]);
        stream(&mut source, PHRASE_TASK, &[], true);
        source.save(&storage).unwrap();
        let kept = TaskRecord {
            state: state.into(),
            ..task_record()
        };
        let later = TaskRecord {
            invocation_id: LATER_INVOCATION.into(),
            sequence: kept.sequence + 1,
            request: serde_json::json!({"call_id": LATER_TASK_CALL}),
            ..task_record()
        };
        let database = SessionDatabase::open(&storage).unwrap();
        let retry = RuntimeRetry::new(None, &|| false);
        for record in [&kept, &later] {
            let transcript = StoredTranscript::new(TASK_TRANSCRIPT).unwrap();
            database
                .save_background_task_runtime(
                    source.id,
                    record,
                    &TranscriptWrite::Save(transcript),
                    &retry,
                )
                .unwrap();
        }
        let [_, later_prompt] = prompt_groups(source.messages())[..] else {
            panic!("the source holds two prompts");
        };
        let target_id = SessionRef::generate();

        fork_stored_session_at(
            &storage,
            &source,
            ForkTarget {
                start: ForkStart {
                    keeps_item_ids,
                    ..ForkStart::default()
                },
                ..target(&target_id)
            },
            &HistoryAnchor::Prompt {
                message: later_prompt,
            },
        )
        .unwrap();

        let fork = crate::open_stored_session(target_id.id(), &storage).unwrap();
        let task = BackgroundLookup::Task {
            task_id: PHRASE_TASK,
            version: None,
        };
        let copied = database
            .background_lookup(target_id.id(), &task)
            .unwrap()
            .expect("the fork keeps the task run its history reaches");
        let fork_calls = all_tool_call_ids(fork.messages());
        assert_eq!(copied.invocation_id, TASK_INVOCATION);
        assert_eq!(copied.owner, JobOwner::Main);
        assert!(fork_calls.contains(&copied.root_call_id));
        assert!(fork_calls.contains(copied.request["call_id"].as_str().unwrap()));
        assert_eq!(
            database
                .background_transcript(target_id.id(), TASK_INVOCATION)
                .unwrap()
                .as_deref(),
            Some(TASK_TRANSCRIPT)
        );
        assert!(
            database
                .background_lookup(
                    target_id.id(),
                    &BackgroundLookup::Invocation(LATER_INVOCATION)
                )
                .unwrap()
                .is_none()
        );
        let source_record = database
            .background_lookup(source.id, &BackgroundLookup::Invocation(TASK_INVOCATION))
            .unwrap()
            .unwrap();
        assert_eq!(source_record.state, state);
        if state == TASK_RUNNING {
            assert_eq!(copied.state, TASK_INTERRUPTED);
            assert_eq!(
                copied.outcome.unwrap()["error"],
                crate::background::FORK_LEFT_RUNNING
            );
        } else {
            assert_eq!(copied.state, state);
            assert_eq!(copied.outcome, kept.outcome);
        }
    }
}
