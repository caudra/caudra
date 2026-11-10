//! Reads a controller asks of the session's runtime, each answered with the revision of the
//! source it read, so a controller that hears two answers keeps the later one.

use std::sync::Arc;

use caudra_providers::{Model, ThinkingConfig};

use super::sidecars::{BtwPrompt, ToolsPreviewSource};
use crate::AgentMode;
use crate::context::{ContextKey, ContextSnapshot, ContextStore, RequestPrefix};
use crate::permissions::{PermissionManager, PermissionRequest};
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

/// The prefix a side question continues: the task's own, or the main conversation's prompt.
#[derive(Clone)]
pub enum BoundPrefix {
    Task(Arc<RequestPrefix>),
    Main(Arc<BtwPrompt>),
}

/// The prefix a side question over `task` would continue: the task's own while the store
/// keeps it, else the main conversation's prompt. Its revision counts both sources' writes.
pub fn bound_prefix(
    context: &ContextStore,
    main: Arc<BtwPrompt>,
    task: Option<&str>,
) -> Revisioned<BoundPrefix> {
    let task = task.map(|task| context.request_prefix_at(&ContextKey::task(task)));
    let context_revision = task.as_ref().map_or(0, |task| task.revision);
    let revision = context_revision + main.revision;
    let value = match task.and_then(|task| task.value) {
        Some(prefix) => BoundPrefix::Task(prefix),
        None => BoundPrefix::Main(main),
    };
    Revisioned { revision, value }
}

/// What a session's runtime answers a [`SessionQuery`] from.
pub struct QuerySources<'a> {
    pub context: &'a ContextStore,
    pub tools_preview: &'a ToolsPreviewSource,
    pub btw_prompt: Arc<BtwPrompt>,
    pub subagent_history: &'a SubagentHistoryStore,
    pub permissions: &'a PermissionManager,
}

impl QuerySources<'_> {
    pub fn answer(self, query: SessionQuery) -> Revisioned<QueryAnswer> {
        match query {
            SessionQuery::ToolsPreview(selection) => self
                .tools_preview
                .preview(&selection)
                .map(QueryAnswer::ToolsPreview),
            SessionQuery::Context(key) => self.context.latest_at(&key).map(QueryAnswer::Context),
            SessionQuery::SubagentHistory => {
                let snapshot = self.subagent_history.snapshot();
                Revisioned {
                    revision: snapshot.revision(),
                    value: QueryAnswer::SubagentHistory(snapshot),
                }
            }
            SessionQuery::RequestPrefix(task) => {
                bound_prefix(self.context, self.btw_prompt, task.as_deref())
                    .map(QueryAnswer::RequestPrefix)
            }
            SessionQuery::PendingRequest(request_id) => self
                .permissions
                .pending_request_at(&request_id)
                .map(|request| QueryAnswer::PendingRequest(request.map(Box::new))),
        }
    }
}
