//! Reads a controller asks of the session's runtime, each answered with the revision of the
//! source it read, so a controller that hears two answers keeps the later one.

use std::sync::Arc;

use caudra_providers::{Model, ThinkingConfig};

use super::sidecars::{BtwPrompt, ToolsPreviewSource};
use crate::AgentMode;
use crate::context::{ContextKey, ContextSnapshot, ContextStore, RequestPrefix};
use crate::permissions::{PermissionManager, PermissionRequest};
use crate::prompt::profile::SystemPromptProfile;
use crate::subagent_history::{SubagentHistorySnapshot, SubagentHistoryStore};

/// What a read answered, with the revision of the source it read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revisioned<T> {
    pub revision: u64,
    pub value: T,
}

impl<T> Revisioned<T> {
    /// Whether this answer read its source before `held` did, so whoever holds `held` keeps it.
    pub fn older_than<U>(&self, held: Option<&Revisioned<U>>) -> bool {
        held.is_some_and(|held| self.revision < held.revision)
    }

    pub fn map<U>(self, map: impl FnOnce(T) -> U) -> Revisioned<U> {
        Revisioned {
            revision: self.revision,
            value: map(self.value),
        }
    }
}

/// A read a controller asks of the session's runtime.
#[derive(Debug, Clone)]
pub enum SessionQuery {
    /// The tools and context the next user message would carry under the selection.
    ToolsPreview(Box<ToolsPreviewSelection>),
    /// The context the request of the key last captured.
    Context(ContextKey),
    /// The session's subagent task records.
    SubagentHistory,
    /// The prefix a side question over the task would send, or with no task the prompt the
    /// main conversation's live request bound.
    RequestPrefix(Option<Arc<str>>),
    /// The permission request still waiting under the id.
    PendingRequest(String),
}

/// The selection a tools preview is read under: the one the next user message would run with.
#[derive(Debug, Clone)]
pub struct ToolsPreviewSelection {
    /// The prompt profile the controller has selected. A runtime bound to another previews
    /// nothing.
    pub profile: String,
    /// The model the next message runs on.
    pub model: Model,
    /// The model the conversation is on, which task bindings follow.
    pub chat_model: Model,
    pub thinking: ThinkingConfig,
    pub mode: AgentMode,
    pub session_plan: bool,
    pub cwd: String,
}

/// What the session's runtime answered a [`SessionQuery`] with.
#[derive(Clone)]
pub enum QueryAnswer {
    ToolsPreview(Option<Arc<ContextSnapshot>>),
    Context(Option<Arc<ContextSnapshot>>),
    SubagentHistory(SubagentHistorySnapshot),
    RequestPrefix(BoundPrefix),
    PendingRequest(Option<Box<PermissionRequest>>),
}

/// The prefix a side question continues: the task's own, or the main conversation's prompt,
/// `edited` while the session's profile builds another prompt than it now.
#[derive(Clone)]
pub enum BoundPrefix {
    Task(Arc<RequestPrefix>),
    Main {
        prompt: Arc<BtwPrompt>,
        edited: bool,
    },
}

/// The prefix a side question over `task` would continue: the task's own while the store
/// keeps it, else the main conversation's prompt, weighed against `profile`, the session's
/// own. Its revision counts both sources' writes.
pub fn bound_prefix(
    context: Option<&ContextStore>,
    main: Option<Arc<BtwPrompt>>,
    profile: Option<&SystemPromptProfile>,
    task: Option<&str>,
) -> Option<Revisioned<BoundPrefix>> {
    let task = task
        .zip(context)
        .map(|(task, context)| context.request_prefix_at(&ContextKey::task(task)));
    let revision = task.as_ref().map_or(0, |task| task.revision)
        + main.as_ref().map_or(0, |main| main.revision);
    let value = match task.and_then(|task| task.value) {
        Some(prefix) => BoundPrefix::Task(prefix),
        None => {
            let prompt = main?;
            BoundPrefix::Main {
                edited: prompt.outdated_by(profile),
                prompt,
            }
        }
    };
    Some(Revisioned { revision, value })
}

/// What a session's runtime answers a [`SessionQuery`] from: every source in the runtime's own
/// process, and those of them a tab shares with an in-process runtime.
#[derive(Default)]
pub struct QuerySources<'a> {
    pub context: Option<&'a ContextStore>,
    pub tools_preview: Option<&'a ToolsPreviewSource>,
    pub btw_prompt: Option<Arc<BtwPrompt>>,
    pub subagent_history: Option<&'a SubagentHistoryStore>,
    pub permissions: Option<&'a PermissionManager>,
    /// The profile the session builds its prompt from now.
    pub profile: Option<Arc<SystemPromptProfile>>,
}

impl QuerySources<'_> {
    /// Whether these sources hold what `query` reads.
    pub fn serve(&self, query: &SessionQuery) -> bool {
        match query {
            SessionQuery::ToolsPreview(_) => self.tools_preview.is_some(),
            SessionQuery::Context(_) => self.context.is_some(),
            SessionQuery::SubagentHistory => self.subagent_history.is_some(),
            SessionQuery::RequestPrefix(_) => self.context.is_some() || self.btw_prompt.is_some(),
            SessionQuery::PendingRequest(_) => self.permissions.is_some(),
        }
    }

    /// What `query` reads, with the revision it read. Nothing when these sources do not hold
    /// it, or when a prefix has neither the task's nor the main prompt to give.
    pub fn answer(self, query: SessionQuery) -> Option<Revisioned<QueryAnswer>> {
        Some(match query {
            SessionQuery::ToolsPreview(selection) => self
                .tools_preview?
                .preview(&selection)
                .map(QueryAnswer::ToolsPreview),
            SessionQuery::Context(key) => self.context?.latest_at(&key).map(QueryAnswer::Context),
            SessionQuery::SubagentHistory => {
                let snapshot = self.subagent_history?.snapshot();
                Revisioned {
                    revision: snapshot.revision(),
                    value: QueryAnswer::SubagentHistory(snapshot),
                }
            }
            SessionQuery::RequestPrefix(task) => bound_prefix(
                self.context,
                self.btw_prompt,
                self.profile.as_deref(),
                task.as_deref(),
            )?
            .map(QueryAnswer::RequestPrefix),
            SessionQuery::PendingRequest(request_id) => self
                .permissions?
                .pending_request_at(&request_id)
                .map(|request| QueryAnswer::PendingRequest(request.map(Box::new))),
        })
    }
}
