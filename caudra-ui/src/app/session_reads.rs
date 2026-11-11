//! What a tab reads of its session's runtime. A runtime in the tab's process answers at once
//! from the sources it shares with the tab. Any other answers later through
//! [`App::ask_runtime_then`], and the tab holds the answer it heard for each read, never one
//! read before the answer it holds.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use caudra_agent::SubagentHistorySnapshot;
use caudra_agent::context::{ContextKey, ContextSnapshot};
use caudra_agent::permissions::PermissionRequest;
use caudra_agent::session::BtwPrompt;
use caudra_agent::session::control::SessionCommand;
use caudra_agent::session::query::{
    BoundPrefix, QueryAnswer, QuerySources, Revisioned, SessionQuery,
};
use tracing::debug;

use super::App;

/// Which read an answer is for: answers to the same read replace one another.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ReadKey {
    ToolsPreview,
    Context(ContextKey),
    SubagentHistory,
    RequestPrefix(Option<Arc<str>>),
    PendingRequest(String),
}

impl From<&SessionQuery> for ReadKey {
    fn from(query: &SessionQuery) -> Self {
        match query {
            SessionQuery::ToolsPreview(_) => Self::ToolsPreview,
            SessionQuery::Context(key) => Self::Context(key.clone()),
            SessionQuery::SubagentHistory => Self::SubagentHistory,
            SessionQuery::RequestPrefix(task) => Self::RequestPrefix(task.clone()),
            SessionQuery::PendingRequest(request_id) => Self::PendingRequest(request_id.clone()),
        }
    }
}

/// The answers a runtime outside the tab's process gave, and the reads it still owes.
#[derive(Default)]
pub(super) struct SessionReads {
    held: HashMap<ReadKey, Revisioned<QueryAnswer>>,
    asking: HashSet<ReadKey>,
}

impl SessionReads {
    /// Holds `answer` unless the answer held for its read was read after it.
    fn land(&mut self, key: ReadKey, answer: Revisioned<QueryAnswer>) {
        if answer.older_than(self.held.get(&key)) {
            debug!(
                ?key,
                revision = answer.revision,
                "a stale session read landed"
            );
            return;
        }
        self.held.insert(key, answer);
    }
}

impl App {
    /// The runtime's sources this tab shares, which it reads as the runtime answers them.
    fn shared_sources(&self) -> QuerySources<'_> {
        QuerySources {
            context: self.context_store.as_ref(),
            tools_preview: self.tools_preview_source.as_deref(),
            btw_prompt: self.btw_prompt.as_ref().map(|prompt| prompt.load_full()),
            subagent_history: self.subagent_history.as_ref(),
            permissions: self.runtime_in_process.then_some(&self.permissions),
            profile: self.state.system_prompt_profile.clone(),
        }
    }

    /// What `query` reads: the answer of the sources the tab shares, else the one the runtime
    /// gave last.
    fn read_session(&self, query: SessionQuery) -> Option<QueryAnswer> {
        let key = ReadKey::from(&query);
        let sources = self.shared_sources();
        if sources.serve(&query) {
            return sources.answer(query).map(|answer| answer.value);
        }
        self.session_reads
            .held
            .get(&key)
            .map(|held| held.value.clone())
    }

    /// Asks the session's runtime for `query` when the tab shares no source of it, one ask
    /// per read at a time.
    pub(super) fn follow_session(&mut self, query: SessionQuery) {
        let key = ReadKey::from(&query);
        if self.shared_sources().serve(&query) || !self.session_reads.asking.insert(key.clone()) {
            return;
        }
        self.ask_session(key, query);
    }

    fn ask_session(&mut self, key: ReadKey, query: SessionQuery) {
        self.ask_runtime_then(
            |reply| SessionCommand::Query { query, reply },
            move |app, answer| {
                app.session_reads.asking.remove(&key);
                match answer {
                    Ok(answer) => app.session_reads.land(key, answer),
                    Err(error) => debug!(?key, %error, "the session's runtime answered no read"),
                }
            },
        );
    }

    pub(super) fn session_context(&self, key: ContextKey) -> Option<Arc<ContextSnapshot>> {
        match self.read_session(SessionQuery::Context(key))? {
            QueryAnswer::Context(snapshot) => snapshot,
            _ => None,
        }
    }

    pub(super) fn session_tools_preview(
        &self,
        query: SessionQuery,
    ) -> Option<Arc<ContextSnapshot>> {
        match self.read_session(query)? {
            QueryAnswer::ToolsPreview(snapshot) => snapshot,
            _ => None,
        }
    }

    pub(super) fn session_subagent_history(&self) -> Option<SubagentHistorySnapshot> {
        match self.read_session(SessionQuery::SubagentHistory)? {
            QueryAnswer::SubagentHistory(history) => Some(history),
            _ => None,
        }
    }

    pub(super) fn session_prefix(&self, task: Option<&str>) -> Option<BoundPrefix> {
        match self.read_session(SessionQuery::RequestPrefix(task.map(Arc::from)))? {
            QueryAnswer::RequestPrefix(prefix) => Some(prefix),
            _ => None,
        }
    }

    /// The prompt the main conversation's run bound.
    pub(super) fn main_prompt(&mut self) -> Option<Arc<BtwPrompt>> {
        self.bound_main_prompt().map(|(prompt, _)| prompt)
    }

    /// [`Self::main_prompt`], and whether the session's profile builds another prompt now.
    pub(super) fn bound_main_prompt(&mut self) -> Option<(Arc<BtwPrompt>, bool)> {
        self.follow_session(SessionQuery::RequestPrefix(None));
        match self.session_prefix(None)? {
            BoundPrefix::Main { prompt, edited } => Some((prompt, edited)),
            BoundPrefix::Task(_) => None,
        }
    }

    pub(super) fn session_pending_request(&self, request_id: &str) -> Option<PermissionRequest> {
        match self.read_session(SessionQuery::PendingRequest(request_id.to_owned()))? {
            QueryAnswer::PendingRequest(request) => request.map(|request| *request),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use caudra_agent::session::control::{ControlCapabilities, SessionController, SessionRequest};
    use caudra_agent::session::query::ToolsPreviewSelection;
    use caudra_agent::{AgentMode, SubagentHistoryStore};
    use caudra_providers::{RequestOptions, ThinkingConfig};
    use serde_json::Value;
    use test_case::test_case;

    use super::*;
    use crate::app::tests::{PendingProvider, test_app};

    const STALE: u64 = 3;
    const FRESH: u64 = 5;
    const TASK: &str = "task-1";
    const STALE_HELD: &str = "an answer read before the one the tab holds replaced it";
    const NOT_ASKED: &str = "the tab never asked its runtime";

    fn tools_preview(app: &App) -> SessionQuery {
        SessionQuery::ToolsPreview(Box::new(ToolsPreviewSelection {
            profile: app.state.system_prompt_profile_name.clone(),
            model: app.state.model.clone(),
            chat_model: app.state.model.clone(),
            thinking: ThinkingConfig::Off,
            mode: AgentMode::Build,
            session_plan: false,
            cwd: app.state.session.cwd.clone(),
        }))
    }

    fn answer(app: &App, query: &SessionQuery) -> QueryAnswer {
        match query {
            SessionQuery::ToolsPreview(_) => QueryAnswer::ToolsPreview(None),
            SessionQuery::Context(_) => QueryAnswer::Context(None),
            SessionQuery::SubagentHistory => {
                QueryAnswer::SubagentHistory(SubagentHistoryStore::default().snapshot())
            }
            SessionQuery::RequestPrefix(_) => QueryAnswer::RequestPrefix(BoundPrefix::Main {
                prompt: Arc::new(BtwPrompt {
                    provider: Arc::new(PendingProvider),
                    model: app.state.model.clone(),
                    system: String::new(),
                    tools: Value::Null,
                    opts: RequestOptions::default(),
                    profile: None,
                    plan: None,
                    revision: 0,
                }),
                edited: false,
            }),
            SessionQuery::PendingRequest(_) => QueryAnswer::PendingRequest(None),
        }
    }

    /// Each read a tab asks of a runtime outside its process, answered fresh and then stale.
    #[test_case(tools_preview ; "tools_preview")]
    #[test_case(|_| SessionQuery::Context(ContextKey::Main) ; "context")]
    #[test_case(|_| SessionQuery::SubagentHistory ; "subagent_history")]
    #[test_case(|_| SessionQuery::RequestPrefix(Some(TASK.into())) ; "request_prefix")]
    #[test_case(|_| SessionQuery::PendingRequest(TASK.into()) ; "pending_request")]
    fn a_stale_answer_landing_after_a_fresh_one_leaves_the_fresh_one(
        query: fn(&App) -> SessionQuery,
    ) {
        let mut app = test_app();
        let (control, requests) = SessionController::channel(ControlCapabilities::all());
        app.session_runtime = Some(Arc::new(control));
        let query = query(&app);
        let key = ReadKey::from(&query);
        for revision in [FRESH, STALE] {
            app.ask_session(key.clone(), query.clone());
            let Ok(SessionRequest::Command(SessionCommand::Query { query, reply })) =
                requests.try_recv()
            else {
                panic!("{NOT_ASKED}");
            };
            reply.send(Ok(Revisioned {
                revision,
                value: answer(&app, &query),
            }));
            for landing in app.take_pending_answers() {
                smol::block_on(landing)(&mut app);
            }
        }
        assert_eq!(
            app.session_reads.held.get(&key).map(|held| held.revision),
            Some(FRESH),
            "{STALE_HELD}"
        );
    }
}
