//! A side question beside the conversation, answered on the agent loop with
//! read-only tools. It sends the conversation's own prefix, so the provider's
//! prompt cache still holds it, keeps its turns in a history the caller owns,
//! and leaves the session as it found it: nothing it does is published,
//! recorded, compacted, or delivered to the conversation.

use std::sync::Arc;

use caudra_config::CODE_TOOL_NAME;
use caudra_providers::{ImageSource, Model};
use caudra_storage::usage_ledger::LedgerPurpose;
use futures_lite::future;
use thiserror::Error;

use super::budget::{CallAllowance, Overrun, RunBudget, SpendFiler};
use super::{Agent, AgentParams, AgentRunParams, History};
use crate::AnswerBroker;
use crate::background::JobView;
use crate::cancel::CancelTrigger;
use crate::commits::CommitRef;
use crate::context::RequestPrefix;
use crate::memory::collections::Collections;
use crate::mentions::Mention;
use crate::prompt::HostContract;
use crate::tools::profile_policy::PLAN_TOOL_NAME;
use crate::tools::{
    BATCH_TOOL_NAME, FILE_GLOB_TOOL_NAME, FILE_GREP_TOOL_NAME, FILE_INDEX_TOOL_NAME,
    FILE_READ_TOOL_NAME, MEMORY_TOOL_NAME, SHELL_TOOL_NAME, SKILL_TOOL_NAME,
    SOURCE_CODE_CONTEXT_TOOL_NAME, SOURCE_CODE_REFS_TOOL_NAME, TASK_CONTROL_TOOL_NAME,
    TOOL_OUTPUT_TOOL_NAME, ToolContext, ToolFilter, VIEW_IMAGE_TOOL_NAME, WEBFETCH_TOOL_NAME,
    WEBSEARCH_TOOL_NAME,
};
use crate::types::{AgentEvent, Envelope};
use crate::{AgentError, AgentInput, AgentMode, DoneReason};

mod event;
mod session;
mod source;
mod suggestion;
mod thread;

pub use event::{
    AsideChange, AsideDelta, AsideEnd, AsideEvent, AsideOutcome, AsideStep, AsideStepKind,
    AsideToolStatus,
};
pub use session::{
    CATCHUP_FOCUS_PREFIX, CATCHUP_HEADER, CATCHUP_PROMPT, REFINE_HEADER, REFINE_PROMPT,
    SUMMARY_HEADER, SUMMARY_PROMPT, SessionAsides, catch_up_question, reads_a_prompt,
};
pub use source::{AsideReply, AsideSource, answer_aside};
pub use suggestion::{
    SUGGEST_HEADER, SuggestForm, SuggestQuestion, SuggestedAnswer, Suggestion, repair_question,
};
pub use thread::{AsideThread, ConversationMark, final_answer, message_text};

/// What a side question may call. Each call is also held to calls whose own
/// effect is a read when it runs, so `shell`, `code`, `task_control`, `memory`
/// and `plan` reach only their reads. `hook` is never declared: `code`'s
/// `hook` module calls it. The `host` module's `execution_environment`
/// is not here: its probes can refresh credentials or run sudo policy hooks,
/// so it is no pure read.
pub const ASIDE_TOOLS: &[&str] = &[
    FILE_READ_TOOL_NAME,
    FILE_GLOB_TOOL_NAME,
    FILE_GREP_TOOL_NAME,
    FILE_INDEX_TOOL_NAME,
    SOURCE_CODE_CONTEXT_TOOL_NAME,
    SOURCE_CODE_REFS_TOOL_NAME,
    WEBSEARCH_TOOL_NAME,
    WEBFETCH_TOOL_NAME,
    SHELL_TOOL_NAME,
    CODE_TOOL_NAME,
    SKILL_TOOL_NAME,
    BATCH_TOOL_NAME,
    TOOL_OUTPUT_TOOL_NAME,
    VIEW_IMAGE_TOOL_NAME,
    TASK_CONTROL_TOOL_NAME,
    MEMORY_TOOL_NAME,
    PLAN_TOOL_NAME,
];
/// Tool calls one side question may make, each call a `code` snippet makes on
/// the host among them. Past them, its calls are refused with
/// [`ASIDE_TOOLS_SPENT`].
pub const MAX_ASIDE_TOOL_CALLS: usize = 60;
/// Responses that still call tools once the calls are spent before the side
/// question is stopped.
const MAX_CALLING_TURNS_AFTER_CAP: usize = 2;
pub const ASIDE_TOOLS_SPENT: &str =
    "This side question has used its tool calls. Answer now from what you have.";
/// Tokens one side question may spend, as [`RunBudget`] counts them, before
/// it is stopped.
pub const MAX_ASIDE_TOKENS: u64 = 200_000;
/// Restated whenever the side history does not already end on it, as the
/// mode contract of the run. It carries the contract's heading, so it stands
/// in for whatever mode the conversation last announced.
pub const ASIDE_REMINDER: &str = "<system-reminder>\n# Host mode contract\n\nThe user is \
asking a side question beside the conversation, not continuing it. Answer that question.\n\
- You have read-only tools: you may read and search files, run read-only commands, and look \
things up, but you cannot change files or any other state.\n\
- The workspace is read as it is now, which may differ from what the conversation above saw.\n\
- Nothing here enters the main conversation.\n</system-reminder>";
const ASIDE_BUDGET: RunBudget =
    RunBudget::counting_host_calls(MAX_ASIDE_TOOL_CALLS, MAX_ASIDE_TOKENS);

/// What a side question asks: its text, and what the composer attached to
/// it, sent as the conversation's own prompts send them.
#[derive(Clone, Debug, Default)]
pub struct AsideQuestion {
    pub text: String,
    pub images: Vec<ImageSource>,
    pub mentions: Vec<Mention>,
    pub commits: Vec<CommitRef>,
}

impl AsideQuestion {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Error)]
pub enum AsideError {
    #[error(transparent)]
    Agent(#[from] AgentError),
    #[error("the side question {0}")]
    OverBudget(Overrun),
}

/// Answers `question` over `history`, the conversation the side question
/// forked plus its own earlier exchanges, which gains this exchange.
///
/// `ctx` is the session's, built for this run: its event sender receives
/// every event the run sends, and cancelling its token stops the run. The
/// run's calls are rooted at `root`. The request goes out as `prefix` sends
/// it, byte for byte under its cache key.
///
/// Nobody answers the run. Its answer channel is closed, so a re-auth or a
/// server's question ends at once rather than taking an answer meant for
/// the conversation. Approvals reach the permission manager, not this
/// channel.
///
/// Each request's spend reaches the sender once as
/// [`AgentEvent::ModelUsage`] under [`LedgerPurpose::Btw`], as it happens,
/// so a run that later fails or is cancelled is still billed. Its
/// `TurnComplete` carries the same purpose and is for display only. A cap
/// stops the run only while it would go on: an answer that went past one
/// is still the answer.
pub async fn run_aside(
    ctx: &ToolContext,
    root: String,
    prefix: &RequestPrefix,
    history: &mut History,
    question: AsideQuestion,
) -> Result<DoneReason, AsideError> {
    run_read_only(ctx, root, prefix, history, question, Conversation::Aside).await
}

pub(crate) enum Conversation {
    Aside,
    Incognito,
}

pub(crate) async fn run_read_only(
    ctx: &ToolContext,
    root: String,
    prefix: &RequestPrefix,
    history: &mut History,
    question: AsideQuestion,
    conversation: Conversation,
) -> Result<DoneReason, AsideError> {
    let (purpose, contract, tool_filter, budget) = match conversation {
        Conversation::Aside => (
            LedgerPurpose::Btw,
            HostContract::Aside,
            aside_filter(ctx, &prefix.model),
            Some(ASIDE_BUDGET),
        ),
        Conversation::Incognito => (
            LedgerPurpose::Incognito,
            HostContract::Incognito,
            crate::incognito::filter(ctx),
            None,
        ),
    };
    let (agent_tx, agent_rx) = flume::unbounded();
    let (stop, cancel) = ctx.cancel.child();
    let answers = Arc::new(AnswerBroker::default());
    answers.close();
    let allowance = CallAllowance::default();
    let params = AgentParams {
        cache_key: prefix.cache_key.clone(),
        tool_filter,
        ..AgentParams::from_context(
            ctx,
            Arc::clone(&prefix.provider),
            prefix.model.clone(),
            root,
        )
    };
    let mut agent = Agent::new_verbatim(
        params,
        AgentRunParams {
            history,
            system: prefix.system.clone(),
            environment: None,
            instructions: None,
            memory: None,
            configuration: None,
            mode_notice: Some(contract),
            event_tx: ctx.event_tx.rebind(agent_tx),
            tools: prefix.tools.clone(),
            tools_fixed: true,
            collections: Collections::default(),
        },
    )
    .with_mcp(ctx.mcp.clone())
    .with_job_view(ctx.job_scope().map(JobView::new))
    .with_cancel(cancel)
    .with_auto_compact(false)
    .with_purpose(purpose.storage_name())
    .with_call_allowance(allowance.clone())
    .with_answers(answers);
    let input = AgentInput {
        paste_ranges: Vec::new(),
        message: question.text,
        message_id: None,
        mode: AgentMode::ReadOnly,
        plan: prefix.plan.clone(),
        images: question.images,
        documents: Vec::new(),
        mentions: question.mentions,
        commits: question.commits,
        preamble: Vec::new(),
        thinking: prefix.opts.thinking.clone(),
        fast: prefix.opts.fast,
        prompt: None,
        resume: false,
    };
    let mut watch = Watch {
        purpose,
        budget,
        spend: SpendFiler {
            events: ctx.event_tx.clone(),
            ledger: None,
        },
        allowance,
        calling_after_cap: 0,
        stop: Some(stop),
        overrun: None,
    };
    let relay = async {
        while let Ok(envelope) = agent_rx.recv_async().await {
            let answered = matches!(
                &envelope.event,
                AgentEvent::TurnComplete(turn) if !turn.message.has_tool_calls()
            );
            watch.take(envelope).await;
            if !answered {
                watch.stop_if_over();
            }
        }
        future::pending().await
    };
    let done = future::or(agent.run(input), relay).await;
    while let Ok(envelope) = agent_rx.try_recv() {
        watch.take(envelope).await;
    }
    let finished = matches!(done, Ok(reason) if reason != DoneReason::Cancelled);
    match watch.overrun {
        Some(overrun) if !finished => Err(AsideError::OverBudget(overrun)),
        _ => Ok(done?),
    }
}

/// The allowlist, narrowed by the configuration and the session's ceiling,
/// and held to calls that only read.
fn aside_filter(ctx: &ToolContext, model: &Model) -> ToolFilter {
    ToolFilter::reads_among(
        ASIDE_TOOLS,
        &ToolFilter::from_config(&ctx.config, model, &[]).intersect(&ctx.tool_ceiling),
    )
}

/// Relays the run's events, settling each request's spend on the way. Under
/// a budget, once the run has made its tool calls, its further calls are
/// refused; it is stopped when it goes on calling or past the token cap.
struct Watch {
    purpose: LedgerPurpose,
    budget: Option<RunBudget>,
    spend: SpendFiler,
    allowance: CallAllowance,
    calling_after_cap: usize,
    stop: Option<CancelTrigger>,
    overrun: Option<Overrun>,
}

impl Watch {
    async fn take(&mut self, mut envelope: Envelope) {
        if let Some(budget) = &mut self.budget {
            budget.observe(&envelope.event);
        }
        if let AgentEvent::TurnComplete(turn) = &mut envelope.event {
            if self.allowance.is_spent() && turn.message.has_tool_calls() {
                self.calling_after_cap += 1;
            }
            turn.purpose = self.purpose;
            self.spend.report(turn, self.purpose).await;
        }
        if self.budget.as_ref().is_some_and(RunBudget::calls_spent) {
            self.allowance.spend();
        }
        let _ = self.spend.events.send_envelope(envelope);
    }

    fn overrun(&self) -> Option<Overrun> {
        let budget = self.budget.as_ref()?;
        if self.calling_after_cap >= MAX_CALLING_TURNS_AFTER_CAP {
            Some(Overrun::ToolCalls)
        } else if budget.tokens() > MAX_ASIDE_TOKENS {
            Some(Overrun::Tokens)
        } else {
            None
        }
    }

    fn stop_if_over(&mut self) {
        if let Some(overrun) = self.overrun()
            && let Some(stop) = self.stop.take()
        {
            self.overrun = Some(overrun);
            stop.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use std::collections::{HashSet, VecDeque};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::slice;
    use std::sync::Mutex;
    use std::time::Duration;

    use caudra_config::decisions::DecisionsConfig;
    use caudra_config::{
        AgentConfig, DefaultEffect, Effect, PermissionRule, PermissionsConfig, ToolKey,
    };
    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::{
        CacheKey, ContentBlock, DOCUMENT_OMITTED_PREFIX, DocumentSource, ImageMediaType, Message,
        ModelInfo, ProviderEvent, RequestOptions, Role, StopReason, StreamResponse, TokenUsage,
    };
    use caudra_storage::StateDir;
    use caudra_storage::background::ShellJobMetadata;
    use caudra_storage::id::{SessionId, SessionRef};
    use caudra_storage::media::MediaStore;
    use caudra_storage::plans::PlanFile;
    use caudra_storage::sessions::SessionDatabase;
    use caudra_storage::usage_ledger::UsageLedger;
    use serde_json::{Map, Value, json};
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::task_runner::TaskHostContext;
    use crate::agent::tool_dispatch::{MCP_NAME_SEPARATOR, MCP_THROUGH_CODE, TOOL_DISABLED_SUFFIX};
    use crate::background::BackgroundTasks;
    use crate::cancel::{CancelMap, CancelToken};
    use crate::code::names::{HOST_MODULE, IMAGE_MODULE};
    use crate::code::runner::{
        RunFuture, ScriptCall, ScriptOutcome, ScriptOutput, ScriptRun, ScriptRunner, ScriptStatus,
        install,
    };
    use crate::code::tool_module::READ_ONLY_UNAVAILABLE;
    use crate::context::{ContextKey, ContextStore};
    use crate::decisions::Decisions;
    use crate::incognito::{Control, Decision, Relay, Update};
    use crate::mcp::recognised_stub_session;
    use crate::memory::compactor::Ledger;
    use crate::permissions::{PermissionManager, PermissionMode};
    use crate::prompt::TASK_MODE_MARKER;
    use crate::tools::execution::configure_declared;
    use crate::tools::native;
    use crate::tools::native::plan::{CWD as PLAN_CWD, PlanTarget};
    use crate::tools::native::skill::{BuiltinSkill, install_builtin_skill};
    use crate::tools::registry::{
        ExecFuture, HeaderFuture, HeaderResult, ParseError, PermissionScopes, Tool, ToolExecResult,
        ToolInvocation, ToolRegistry,
    };
    use crate::tools::test_support::NamedMock;
    use crate::tools::{
        DescriptionContext, EXECUTION_ENVIRONMENT_TOOL_NAME, FILE_EDIT_TOOL_NAME,
        FILE_WRITE_TOOL_NAME, FileReadTracker, READ_ONLY_TOOL_RESTRICTED, TASK_TOOL_NAME,
        ToolEffect, standalone_tool_ctx,
    };
    use crate::types::ToolOutput;
    use crate::{Envelope, EventSender, StoredSession, SubagentHistoryStore, ToolDoneEvent};

    const MODEL_SPEC: &str = "anthropic/claude-sonnet-4-5";
    const WINDOW: u32 = 50_000;
    const NEAR_FULL: u64 = WINDOW as u64 - 1;
    const OVER_BUDGET: u64 = 200_001;
    const PROJECT: &str = "/tmp";
    const PROJECT_FILE: &str = "aside.rs";
    const SYSTEM: &str = "the main conversation's system prompt";
    const CACHE_TASK: &str = "main";
    const BASE: &str = "earlier in the conversation";
    const QUESTION: &str = "what does run_aside return?";
    const FOLLOW_UP: &str = "and when does it fail?";
    const ANSWER: &str = "the done reason";
    const CALL_ID: &str = "toolu_aside";
    const RAN: &str = "the mock ran";
    const COMMAND_FIELD: &str = "command";
    const READ_ONLY_COMMAND: &str = "git status";
    const WRITING_COMMAND: &str = "touch x";
    const SKILL_NAME: &str = "aside-test-skill";
    const SKILL_BODY: &str = "how to answer a side question";
    const LOOKUP_SERVER: &str = "home-assistant";
    const LOOKUP_TOOL: &str = "stub.lookup";
    const LOOKUP_NAMESPACE: &str = "stub";
    const LOOKUP_METHOD: &str = "lookup";
    const LOOKUP_RESULT: &str = "the kitchen light is on";
    const SNIPPET: &str = "await stub.lookup()";
    const ENVIRONMENT_METHOD: &str = "environment";
    const GENERATE_METHOD: &str = "generate";
    const ROOT: &str = "aside-call";
    const MAIN_ANSWER: &str = "an answer the main chat is owed";
    const AUTH_ERROR_STATUS: u16 = 401;
    const AUTH_ERROR_MESSAGE: &str = "expired";
    const DECISION_PROVIDER: &str = "decider";
    const DECISION_MODEL: &str = "decider-1";
    const DECISION_TOKENS: u64 = 12;
    const ONE_TURN: u32 = 1;
    const IMAGE_DATA: &str = "aGVsbG8=";
    const PDF_URL: &str = "https://example.com/paper.pdf";
    const PDF_DATA: &str = "JVBERi0xLjc=";
    const STATE_DIR: &str = "state";
    const JOB_CALL: &str = "toolu_job";
    const JOB_COMMAND: &str = "cargo test";
    const JOB_TIMEOUT_MS: u64 = 600_000;
    const JOB_MODE: &str = "build";
    const JOB_RUNNING: &str = "running";
    const ACTION_FIELD: &str = "action";
    const TASK_ID_FIELD: &str = "task_id";
    const GUIDE_MESSAGE_FIELD: &str = "message";
    const PATH_FIELD: &str = "path";
    const CONTENT_FIELD: &str = "content";
    const LIST_ACTION: &str = "list";
    const STATUS_ACTION: &str = "status";
    const CANCEL_ACTION: &str = "cancel";
    const BACKGROUND_ACTION: &str = "background";
    const GUIDE_ACTION: &str = "guide";
    const READ_ACTION: &str = "read";
    const WRITE_ACTION: &str = "write";
    const DELETE_ACTION: &str = "delete";
    const NOTE: &str = "aside.md";
    const PLAN_FILE: &str = "plan.md";
    const PLAN_BODY: &str = "the plan the conversation works on";
    const MOCKS: &[(&str, ToolEffect, bool)] = &[
        (FILE_READ_TOOL_NAME, ToolEffect::ReadOnly, false),
        (EXECUTION_ENVIRONMENT_TOOL_NAME, ToolEffect::Mutating, false),
        (FILE_GREP_TOOL_NAME, ToolEffect::ReadOnly, false),
        (FILE_WRITE_TOOL_NAME, ToolEffect::Mutating, false),
        (FILE_EDIT_TOOL_NAME, ToolEffect::Mutating, false),
        (SHELL_TOOL_NAME, ToolEffect::Mutating, true),
    ];

    struct Request {
        system: String,
        tools: Value,
        cache_key: Option<CacheKey>,
        messages: Vec<Message>,
    }

    /// Answers each request with the next scripted response after yielding
    /// once, so the events of the turn before reach the relay first.
    struct ScriptedProvider {
        responses: Mutex<VecDeque<Result<StreamResponse, AgentError>>>,
        requests: Arc<Mutex<Vec<Request>>>,
    }

    impl Provider for ScriptedProvider {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            messages: &'a [Message],
            system: &'a str,
            tools: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            cache_key: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                self.requests.lock().unwrap().push(Request {
                    system: system.to_owned(),
                    tools: tools.clone(),
                    cache_key: cache_key.cloned(),
                    messages: messages.to_vec(),
                });
                future::yield_now().await;
                self.responses
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("a scripted response")
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn adjust_model(&self, model: &mut Model) {
            model.context_window = WINDOW;
        }
    }

    /// Stands in for a Workcell tool under its real name and registered
    /// effect. A `shell` call narrows to read-only for `READ_ONLY_COMMAND`
    /// alone, as the real classifier would.
    struct Mock {
        name: &'static str,
        read_only_calls: bool,
    }

    struct MockCall {
        command: Option<String>,
    }

    impl Tool for Mock {
        fn name(&self) -> &str {
            self.name
        }

        fn description(&self, _: &DescriptionContext) -> Cow<'_, str> {
            RAN.into()
        }

        fn schema(&self) -> Value {
            json!({"type": "object"})
        }

        fn has_read_only_calls(&self) -> bool {
            self.read_only_calls
        }

        fn parse(&self, input: &Value) -> Result<Box<dyn ToolInvocation>, ParseError> {
            Ok(Box::new(MockCall {
                command: input
                    .get(COMMAND_FIELD)
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            }))
        }
    }

    impl ToolInvocation for MockCall {
        fn start_header(&self, _root: &Path) -> HeaderFuture {
            HeaderFuture::Ready(HeaderResult::plain(RAN.into()))
        }

        fn permission_scopes<'a>(
            &'a self,
            _ctx: &'a ToolContext,
        ) -> BoxFuture<'a, Option<PermissionScopes>> {
            let scope = self
                .command
                .clone()
                .unwrap_or_else(|| format!("{PROJECT}/{PROJECT_FILE}"));
            Box::pin(future::ready(Some(PermissionScopes::single(scope))))
        }

        fn call_effect(&self, registered: ToolEffect) -> ToolEffect {
            match self.command.as_deref() {
                Some(READ_ONLY_COMMAND) => ToolEffect::ReadOnly,
                _ => registered,
            }
        }

        fn execute<'a>(self: Box<Self>, _: &'a ToolContext) -> ExecFuture<'a> {
            Box::pin(async { ToolExecResult::from(Ok::<_, String>(ToolOutput::Plain(RAN.into()))) })
        }
    }

    /// Runs any snippet as `times` `namespace.method()` calls in turn and
    /// returns what the last answered.
    struct CallingRunner {
        namespace: &'static str,
        method: &'static str,
        times: usize,
    }

    impl CallingRunner {
        fn once(namespace: &'static str, method: &'static str) -> Self {
            Self {
                namespace,
                method,
                times: 1,
            }
        }
    }

    impl ScriptRunner for CallingRunner {
        fn run(&self, run: ScriptRun) -> RunFuture {
            let (namespace, method, times) = (self.namespace, self.method, self.times);
            Box::pin(async move {
                let mut reply = Ok(Value::Null);
                for _ in 0..times {
                    let invocation = run.host.call(ScriptCall {
                        namespace: Some(namespace.to_owned()),
                        name: method.to_owned(),
                        args: Vec::new(),
                        kwargs: Map::new(),
                        timeout: None,
                        key: None,
                    });
                    reply = invocation.reply().await;
                }
                ScriptOutcome {
                    output: Some(ScriptOutput {
                        result: reply.unwrap_or_else(|error| Value::from(error.message)),
                        diagnostic: None,
                        ..ScriptOutput::refused(ScriptStatus::Completed, String::new())
                    }),
                    ..ScriptOutcome::default()
                }
            })
        }
    }

    struct Fixture {
        ctx: ToolContext,
        events: flume::Receiver<Envelope>,
        requests: Arc<Mutex<Vec<Request>>>,
        prefix: RequestPrefix,
    }

    impl Fixture {
        fn new(responses: Vec<StreamResponse>, mode: PermissionMode) -> Self {
            Self::replying(responses.into_iter().map(Ok).collect(), mode)
        }

        fn replying(
            replies: VecDeque<Result<StreamResponse, AgentError>>,
            mode: PermissionMode,
        ) -> Self {
            Self::deciding(replies, mode, vec![])
        }

        /// Asks before running `command` in the shell while in Ask mode.
        fn asking(command: &str, responses: Vec<StreamResponse>) -> Self {
            let ask = PermissionRule {
                tool: ToolKey::native(SHELL_TOOL_NAME),
                scope: Some(command.into()),
                effect: Effect::Ask,
            };
            Self::deciding(
                responses.into_iter().map(Ok).collect(),
                PermissionMode::Ask,
                vec![ask],
            )
        }

        fn deciding(
            replies: VecDeque<Result<StreamResponse, AgentError>>,
            mode: PermissionMode,
            rules: Vec<PermissionRule>,
        ) -> Self {
            let (tx, events) = flume::unbounded();
            let permissions = Arc::new(PermissionManager::new_nonpersistent(
                PermissionsConfig {
                    default: DefaultEffect::Allow,
                    rules,
                    ..Default::default()
                },
                PathBuf::from(PROJECT),
                Arc::default(),
            ));
            permissions.set_session_mode(Some(mode));
            let registry = Arc::new(ToolRegistry::new());
            native::register(&registry).unwrap();
            for &(name, effect, read_only_calls) in MOCKS {
                registry
                    .register_audited(
                        Arc::new(Mock {
                            name,
                            read_only_calls,
                        }),
                        NamedMock::source(),
                        effect,
                    )
                    .unwrap();
            }
            let ctx = standalone_tool_ctx(
                &AgentMode::Build,
                &EventSender::new(tx, 0),
                CancelToken::none(),
                permissions,
                FileReadTracker::fresh(),
                None,
                registry,
            );
            let requests = Arc::default();
            let provider = Arc::new(ScriptedProvider {
                responses: Mutex::new(replies),
                requests: Arc::clone(&requests),
            });
            Self {
                ctx,
                events,
                requests,
                prefix: main_prefix(provider),
            }
        }

        fn ask(&self, history: &mut History, question: &str) -> Result<DoneReason, AsideError> {
            self.ask_with(history, AsideQuestion::text(question))
        }

        fn ask_with(
            &self,
            history: &mut History,
            question: AsideQuestion,
        ) -> Result<DoneReason, AsideError> {
            let asked = run_aside(&self.ctx, ROOT.to_owned(), &self.prefix, history, question);
            assert_send(&asked);
            smol::block_on(asked)
        }

        fn events(&self) -> Vec<AgentEvent> {
            self.events
                .try_iter()
                .map(|envelope| envelope.event)
                .collect()
        }
    }

    fn assert_send<T: Send>(_: &T) {}

    /// A session's host for launched agents, on `ctx`'s chat model in build.
    fn host_of(ctx: &ToolContext) -> TaskHostContext {
        let provider = Arc::clone(&ctx.provider);
        let model = Arc::clone(&ctx.model);
        TaskHostContext::from_tool_context(
            ctx,
            Arc::new(move || (Arc::clone(&provider), Arc::clone(&model))),
            Arc::new(|| AgentMode::Build),
            Arc::new(CancelMap::new()),
        )
    }

    /// The main conversation's tools, configured for a session with background work.
    fn main_tools() -> Value {
        let mut tools = Value::Array(
            [
                FILE_READ_TOOL_NAME,
                SHELL_TOOL_NAME,
                TASK_TOOL_NAME,
                CODE_TOOL_NAME,
            ]
            .iter()
            .map(|name| {
                json!({
                    "name": name,
                    "description": RAN,
                    "input_schema": {"type": "object", "properties": {}},
                })
            })
            .collect(),
        );
        configure_declared(&mut tools, &AgentConfig::default(), true, true);
        tools
    }

    fn main_prefix(provider: Arc<dyn Provider>) -> RequestPrefix {
        RequestPrefix {
            provider,
            model: Model::from_spec(MODEL_SPEC).unwrap(),
            system: SYSTEM.to_owned(),
            tools: main_tools(),
            opts: RequestOptions::default(),
            cache_key: Some(CacheKey::task(None, CACHE_TASK)),
            plan: None,
        }
    }

    fn forked() -> History {
        History::new(vec![
            Message::user(BASE.to_owned()),
            assistant(vec![ContentBlock::Text { text: BASE.into() }]),
        ])
    }

    fn assistant(content: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::Assistant,
            content,
            ..Default::default()
        }
    }

    fn response(content: Vec<ContentBlock>, stop: StopReason, input: u64) -> StreamResponse {
        StreamResponse {
            message: assistant(content),
            usage: TokenUsage {
                input,
                ..TokenUsage::default()
            },
            stop_reason: Some(stop),
            ..Default::default()
        }
    }

    fn answer() -> StreamResponse {
        response(
            vec![ContentBlock::Text {
                text: ANSWER.into(),
            }],
            StopReason::EndTurn,
            0,
        )
    }

    fn calling(tool: &str, input: Value, usage: u64) -> Vec<StreamResponse> {
        vec![
            response(
                vec![ContentBlock::tool_use(CALL_ID, tool, input)],
                StopReason::ToolUse,
                usage,
            ),
            answer(),
        ]
    }

    /// The result the call got, and whether it was an error.
    fn result(history: &History) -> (String, bool) {
        history
            .as_slice()
            .iter()
            .flat_map(|message| &message.content)
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    is_error,
                    ..
                } if tool_use_id == CALL_ID => Some((content.clone(), *is_error)),
                _ => None,
            })
            .expect("the call has a result")
    }

    fn texts(messages: &[Message]) -> Vec<String> {
        messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_prefix_goes_out_byte_for_byte_under_its_cache_key() {
        let fixture = Fixture::new(vec![answer()], PermissionMode::Ask);
        let mut rebuilt = fixture.prefix.tools.clone();
        configure_declared(&mut rebuilt, &AgentConfig::default(), false, false);
        assert_ne!(
            rebuilt, fixture.prefix.tools,
            "the tools differ for a run without jobs"
        );

        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );

        let requests = fixture.requests.lock().unwrap();
        let [request] = requests.as_slice() else {
            panic!("one request");
        };
        assert_eq!(request.system, SYSTEM);
        assert_eq!(
            serde_json::to_string(&request.tools).unwrap(),
            serde_json::to_string(&fixture.prefix.tools).unwrap()
        );
        assert_eq!(request.cache_key, fixture.prefix.cache_key);
        let sent = texts(&request.messages);
        assert_eq!(sent[..2], [BASE, BASE]);
        assert!(sent.iter().any(|text| text == QUESTION), "{sent:?}");
        assert!(sent.iter().any(|text| text == ASIDE_REMINDER), "{sent:?}");
    }

    #[test]
    fn the_reminder_is_the_mode_contract_and_rides_once_per_thread() {
        assert!(ASIDE_REMINDER.contains(TASK_MODE_MARKER));
        let fixture = Fixture::new(vec![answer(), answer()], PermissionMode::Ask);
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();
        fixture.ask(&mut history, FOLLOW_UP).unwrap();

        let reminders = texts(history.as_slice())
            .iter()
            .filter(|text| *text == ASIDE_REMINDER)
            .count();
        assert_eq!(reminders, 1);
        assert_eq!(texts(history.as_slice()).last().unwrap(), ANSWER);
    }

    #[test]
    fn what_the_composer_attached_goes_out_with_the_question() {
        let fixture = Fixture::new(vec![answer()], PermissionMode::Ask);
        let mut history = forked();
        let question = AsideQuestion {
            images: vec![ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA))],
            mentions: vec![Mention::new(format!("{PROJECT}/{PROJECT_FILE}"), None)],
            ..AsideQuestion::text(QUESTION)
        };
        fixture.ask_with(&mut history, question).unwrap();

        let requests = fixture.requests.lock().unwrap();
        let [request] = requests.as_slice() else {
            panic!("one request");
        };
        let asked = request
            .messages
            .iter()
            .find(|message| {
                texts(slice::from_ref(message))
                    .iter()
                    .any(|text| text == QUESTION)
            })
            .expect("the question went out");
        assert!(
            asked
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Image { .. })),
            "{asked:?}"
        );
        let sent = texts(&request.messages);
        assert!(
            sent.iter()
                .any(|text| text.contains(PROJECT_FILE) && text.contains(RAN)),
            "{sent:?}"
        );
    }

    /// A resumed session holds only a reference to a PDF. The run loads it
    /// before it sends, so the PDF goes out attached while its file exists,
    /// and as a note to fetch it again only once the file is gone.
    #[test_case(true ; "stored_file_attaches")]
    #[test_case(false ; "missing_file_becomes_a_note")]
    fn a_restored_pdf_is_loaded_before_the_side_question_sends(file_exists: bool) {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_path_buf()));
        let mut document = DocumentSource {
            url: PDF_URL.into(),
            filename: None,
            page_count: 1,
            stored: None,
            data: Some(Arc::from(PDF_DATA)),
        };
        document.store_in(&store).unwrap();
        document.data = None;
        if !file_exists {
            fs::remove_file(store.path(&document.stored.as_ref().unwrap().sha256)).unwrap();
        }
        let mut result = Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: CALL_ID.into(),
                content: ANSWER.into(),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        };
        result
            .tool_result_documents
            .insert(CALL_ID.into(), vec![document]);
        let messages = vec![
            Message::user(BASE.into()),
            assistant(vec![ContentBlock::tool_use(
                CALL_ID,
                FILE_READ_TOOL_NAME,
                json!({}),
            )]),
            result,
        ];
        let mut fixture = Fixture::new(vec![answer()], PermissionMode::Ask);
        fixture.prefix.model.supports_pdf = true;
        let host = host_of(&fixture.ctx);
        let (events, _received) = flume::unbounded();

        let (_, done) = smol::block_on(answer_aside(
            &host,
            &fixture.prefix,
            messages,
            &store,
            EventSender::new(events, 0),
            CancelToken::none(),
            AsideQuestion::text(QUESTION),
        ));

        assert_eq!(done, Ok(DoneReason::EndTurn));
        let requests = fixture.requests.lock().unwrap();
        let [request] = requests.as_slice() else {
            panic!("one request");
        };
        let attached: Vec<_> = request
            .messages
            .iter()
            .flat_map(Message::result_documents)
            .map(|document| document.data.as_deref())
            .collect();
        let noted = request.messages.iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { content, .. }
                    if content.contains(DOCUMENT_OMITTED_PREFIX))
            })
        });
        if file_exists {
            assert_eq!(attached, [Some(PDF_DATA)]);
        } else {
            assert!(attached.is_empty());
        }
        assert_eq!(noted, !file_exists);
    }

    /// A side question runs under an id the session mints, which the provider of the next one
    /// then names a call. The call goes by another id.
    #[test]
    fn a_call_named_as_a_side_question_went_by_gets_a_fresh_id() {
        let temp = TempDir::new().unwrap();
        let store = MediaStore::new(&StateDir::from_path(temp.path().to_path_buf()));
        let fixture = Fixture::new(Vec::new(), PermissionMode::Ask);
        let provider = Arc::new(ScriptedProvider {
            responses: Mutex::new(VecDeque::from([Ok(answer())])),
            requests: Arc::default(),
        });
        let prefix = main_prefix(provider.clone());
        let host = host_of(&fixture.ctx);
        let (events, _received) = flume::unbounded();
        let ask = || {
            smol::block_on(answer_aside(
                &host,
                &prefix,
                Vec::new(),
                &store,
                EventSender::new(events.clone(), 0),
                CancelToken::none(),
                AsideQuestion::text(QUESTION),
            ))
        };

        assert_eq!(ask().1, Ok(DoneReason::EndTurn));
        let [root]: [String; 1] = Vec::from_iter(host.call_ids.held()).try_into().unwrap();
        let echoed = ContentBlock::tool_use(&root, FILE_READ_TOOL_NAME, json!({}));
        provider.responses.lock().unwrap().extend([
            Ok(response(vec![echoed], StopReason::ToolUse, 0)),
            Ok(answer()),
        ]);
        let (messages, _) = ask();

        let calls: Vec<_> = messages
            .iter()
            .flat_map(Message::tool_uses)
            .map(|(id, _, _)| id)
            .collect();
        assert_eq!(calls.len(), 1);
        assert_ne!(calls[0], root);
    }

    #[test_case(FILE_READ_TOOL_NAME, json!({}), true ; "project_read")]
    #[test_case(MEMORY_TOOL_NAME, json!({COMMAND_FIELD: WRITE_ACTION, PATH_FIELD: NOTE, CONTENT_FIELD: ANSWER}), false ; "memory_write")]
    #[test_case(FILE_WRITE_TOOL_NAME, json!({}), false ; "file_write")]
    #[test_case(SHELL_TOOL_NAME, json!({COMMAND_FIELD: WRITING_COMMAND}), false ; "writing_shell")]
    #[test_case(SHELL_TOOL_NAME, json!({COMMAND_FIELD: READ_ONLY_COMMAND}), true ; "reading_shell")]
    fn incognito_keeps_only_usage(tool: &str, input: Value, runs: bool) {
        const MARKER: &str = "incognito-storage-canary-593014";
        const INPUT: u64 = 392;
        let root = TempDir::new().unwrap();
        let state = StateDir::from_path(root.path().join(STATE_DIR));
        let fixture = Fixture::new(calling(tool, input, INPUT), PermissionMode::Yolo);
        let (events, updates) = flume::unbounded();
        let relay = Relay {
            ledger: Ledger {
                state: state.clone(),
                cwd: PROJECT.into(),
            },
            rx: fixture.events,
            events: &events,
            decisions: flume::unbounded().1,
            allows_yolo: true,
            steps: Mutex::new(None),
        };
        let mut history = History::default();
        let reply = smol::block_on(relay.answer(
            &fixture.ctx,
            &fixture.prefix,
            &mut history,
            MARKER.into(),
        ))
        .unwrap();
        assert_eq!(reply, ANSWER);
        let (content, error) = result(&history);
        assert_eq!(error, !runs, "{content}");
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let sent = texts(&requests[0].messages);
        assert!(sent.iter().any(|text| text == MARKER));
        assert!(sent.iter().any(|text| text == crate::incognito::REMINDER));
        assert_eq!(content.contains(RAN), runs);
        assert_eq!(
            updates
                .try_iter()
                .filter(|event| matches!(event, Update::Usage { .. }))
                .count(),
            2
        );
        let totals = UsageLedger::open(&state).unwrap().lifetime().unwrap();
        assert_eq!(totals.by_purpose.len(), 1);
        let spend = &totals.by_purpose[0];
        assert_eq!(spend.label, LedgerPurpose::Incognito.storage_name());
        assert_eq!(spend.input, INPUT);
        assert!(
            !SessionDatabase::open_state(&state)
                .unwrap()
                .has_sessions()
                .unwrap()
        );
        for path in fs::read_dir(root.path().join(STATE_DIR)).unwrap() {
            let path = path.unwrap().path();
            if path.is_file() {
                assert!(
                    !fs::read(path)
                        .unwrap()
                        .windows(MARKER.len())
                        .any(|bytes| bytes == MARKER.as_bytes())
                );
            }
        }
    }

    const PROMPT_WAIT: Duration = Duration::from_secs(10);
    const START_STEP: &str = "start";
    const DONE_STEP: &str = "done";

    /// Steps that name the calls they hear.
    struct NamedSteps;

    impl crate::incognito::Steps for NamedSteps {
        fn steps(&mut self, event: &AgentEvent) -> Vec<Update> {
            let step = match event {
                AgentEvent::ToolStart(_) => START_STEP,
                AgentEvent::ToolDone(_) => DONE_STEP,
                _ => return Vec::new(),
            };
            vec![Update::Session {
                update: json!(step),
            }]
        }
    }

    #[test]
    fn incognito_steps_replace_tool_names() {
        let root = TempDir::new().unwrap();
        let fixture = Fixture::new(
            calling(FILE_READ_TOOL_NAME, json!({}), 0),
            PermissionMode::Yolo,
        );
        let (events, updates) = flume::unbounded();
        let relay = Relay {
            ledger: Ledger {
                state: StateDir::from_path(root.path().join(STATE_DIR)),
                cwd: PROJECT.into(),
            },
            rx: fixture.events,
            events: &events,
            decisions: flume::unbounded().1,
            allows_yolo: true,
            steps: Mutex::new(Some(Box::new(NamedSteps))),
        };
        smol::block_on(relay.answer(
            &fixture.ctx,
            &fixture.prefix,
            &mut History::default(),
            QUESTION.into(),
        ))
        .unwrap();
        let updates: Vec<Update> = updates.try_iter().collect();
        let stepped: HashSet<&str> = updates
            .iter()
            .filter_map(|update| match update {
                Update::Session { update } => update.as_str(),
                _ => None,
            })
            .collect();
        assert_eq!(stepped, HashSet::from([START_STEP, DONE_STEP]));
        assert!(
            !updates
                .iter()
                .any(|update| matches!(update, Update::Text { .. } | Update::Tool { .. }))
        );
        assert!(
            updates
                .iter()
                .any(|update| matches!(update, Update::Usage { .. }))
        );
    }

    #[test_case(true ; "allowed")]
    #[test_case(false ; "capped")]
    fn yolo_mid_turn_settles_a_prompt_only_where_allowed(allows_yolo: bool) {
        let root = TempDir::new().unwrap();
        let fixture = Fixture::asking(
            READ_ONLY_COMMAND,
            calling(
                SHELL_TOOL_NAME,
                json!({COMMAND_FIELD: READ_ONLY_COMMAND}),
                0,
            ),
        );
        let (events, updates) = flume::unbounded();
        let (control, decisions) = flume::unbounded();
        let relay = Relay {
            ledger: Ledger {
                state: StateDir::from_path(root.path().join(STATE_DIR)),
                cwd: PROJECT.into(),
            },
            rx: fixture.events,
            events: &events,
            decisions,
            allows_yolo,
            steps: Mutex::new(Some(Box::new(NamedSteps))),
        };
        let steer = async {
            loop {
                if let Update::Permission { id, .. } = updates.recv_async().await.unwrap() {
                    control.send(Control::Yolo(true)).unwrap();
                    if !allows_yolo {
                        let deny = Decision {
                            id: id.clone(),
                            allow: false,
                        };
                        control.send(deny.into()).unwrap();
                    }
                    return id;
                }
            }
        };
        let mut history = History::default();
        let (reply, asked) = smol::block_on(future::or(
            future::zip(
                relay.answer(&fixture.ctx, &fixture.prefix, &mut history, QUESTION.into()),
                steer,
            ),
            async {
                smol::Timer::after(PROMPT_WAIT).await;
                panic!("the read never settled");
            },
        ));
        assert_eq!(reply.unwrap(), ANSWER);
        let (content, error) = result(&history);
        assert_eq!(error, !allows_yolo, "{content}");
        assert_eq!(content.contains(RAN), allows_yolo);
        assert_eq!(fixture.ctx.permissions.is_yolo(), allows_yolo);
        assert!(
            updates
                .try_iter()
                .any(|update| matches!(update, Update::Settled { id } if id == asked))
        );
    }

    #[test_case(FILE_READ_TOOL_NAME, json!({}), RAN ; "file_read")]
    #[test_case(FILE_GREP_TOOL_NAME, json!({}), RAN ; "file_grep")]
    #[test_case(SHELL_TOOL_NAME, json!({COMMAND_FIELD: READ_ONLY_COMMAND}), RAN ; "read_only_shell")]
    #[test_case(SKILL_TOOL_NAME, json!({"name": SKILL_NAME}), SKILL_BODY ; "skill")]
    fn a_read_runs(tool: &str, input: Value, expected: &str) {
        install_builtin_skill(BuiltinSkill {
            name: SKILL_NAME.into(),
            description: SKILL_BODY.into(),
            resolve: Box::new(|_| (SKILL_BODY.into(), None)),
            pages: None,
        });
        let fixture = Fixture::new(calling(tool, input, 0), PermissionMode::Ask);
        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );
        let (content, is_error) = result(&history);
        assert!(!is_error && content.contains(expected), "{content}");
    }

    #[test_case(FILE_WRITE_TOOL_NAME, json!({}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Ask ; "file_write_ask")]
    #[test_case(FILE_WRITE_TOOL_NAME, json!({}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Auto ; "file_write_auto")]
    #[test_case(FILE_WRITE_TOOL_NAME, json!({}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Yolo ; "file_write_yolo")]
    #[test_case(FILE_EDIT_TOOL_NAME, json!({}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Ask ; "file_edit_ask")]
    #[test_case(FILE_EDIT_TOOL_NAME, json!({}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Auto ; "file_edit_auto")]
    #[test_case(FILE_EDIT_TOOL_NAME, json!({}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Yolo ; "file_edit_yolo")]
    #[test_case(SHELL_TOOL_NAME, json!({COMMAND_FIELD: WRITING_COMMAND}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Ask ; "writing_shell_ask")]
    #[test_case(SHELL_TOOL_NAME, json!({COMMAND_FIELD: WRITING_COMMAND}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Auto ; "writing_shell_auto")]
    #[test_case(SHELL_TOOL_NAME, json!({COMMAND_FIELD: WRITING_COMMAND}), READ_ONLY_TOOL_RESTRICTED, PermissionMode::Yolo ; "writing_shell_yolo")]
    #[test_case(TASK_TOOL_NAME, json!({}), TOOL_DISABLED_SUFFIX, PermissionMode::Ask ; "task_ask")]
    #[test_case(TASK_TOOL_NAME, json!({}), TOOL_DISABLED_SUFFIX, PermissionMode::Auto ; "task_auto")]
    #[test_case(TASK_TOOL_NAME, json!({}), TOOL_DISABLED_SUFFIX, PermissionMode::Yolo ; "task_yolo")]
    fn a_write_is_refused_in_every_permission_mode(
        tool: &str,
        input: Value,
        refusal: &str,
        mode: PermissionMode,
    ) {
        let fixture = Fixture::new(calling(tool, input, 0), mode);
        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );
        let (content, is_error) = result(&history);
        assert!(is_error && content.contains(refusal), "{content}");
        assert!(!content.contains(RAN), "{content}");
    }

    #[test_case(true, true ; "a_read_only_mcp_call_runs")]
    #[test_case(false, false ; "a_writing_mcp_call_is_refused")]
    fn code_reaches_only_read_only_host_calls(annotated_read_only: bool, runs: bool) {
        install(Arc::new(CallingRunner::once(
            LOOKUP_NAMESPACE,
            LOOKUP_METHOD,
        )));
        let mut fixture = Fixture::new(
            calling(CODE_TOOL_NAME, json!({"code": SNIPPET}), 0),
            PermissionMode::Yolo,
        );
        fixture.ctx.mcp = Some(recognised_stub_session(
            LOOKUP_SERVER,
            &[(LOOKUP_TOOL, annotated_read_only)],
            json!({"content": [{"type": "text", "text": LOOKUP_RESULT}]}),
        ));
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();
        let (content, _) = result(&history);
        assert_eq!(content.contains(LOOKUP_RESULT), runs, "{content}");
    }

    /// MCP tools are never declared, so a call by a server tool's name runs
    /// nothing, read-only or not, and points the model to `code`.
    #[test_case(true ; "read_only")]
    #[test_case(false ; "writing")]
    fn a_direct_mcp_call_points_to_code(annotated_read_only: bool) {
        let direct = format!("{LOOKUP_SERVER}{MCP_NAME_SEPARATOR}{LOOKUP_TOOL}");
        let mut fixture = Fixture::new(calling(&direct, json!({}), 0), PermissionMode::Yolo);
        fixture.ctx.mcp = Some(recognised_stub_session(
            LOOKUP_SERVER,
            &[(LOOKUP_TOOL, annotated_read_only)],
            json!({"content": [{"type": "text", "text": LOOKUP_RESULT}]}),
        ));
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();
        let (content, is_error) = result(&history);
        assert!(is_error && content.contains(MCP_THROUGH_CODE), "{content}");
        assert!(!content.contains(LOOKUP_RESULT), "{content}");
    }

    /// The host's environment is no pure read: its probes can refresh
    /// credentials, so it is refused like a write.
    #[test_case(HOST_MODULE, ENVIRONMENT_METHOD ; "host_environment_is_refused")]
    #[test_case(IMAGE_MODULE, GENERATE_METHOD ; "image_generate_is_refused")]
    fn code_modules_that_only_change_are_refused(namespace: &'static str, method: &'static str) {
        install(Arc::new(CallingRunner::once(namespace, method)));
        let fixture = Fixture::new(
            calling(CODE_TOOL_NAME, json!({"code": SNIPPET}), 0),
            PermissionMode::Yolo,
        );
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();
        let (content, _) = result(&history);
        assert!(content.contains(READ_ONLY_UNAVAILABLE), "{content}");
        assert!(!content.contains(RAN), "{content}");
    }

    /// A session with one job running in its main scope.
    struct RunningJob {
        _root: TempDir,
        tasks: BackgroundTasks,
        session: SessionId,
        task_id: String,
    }

    impl RunningJob {
        fn start() -> Self {
            smol::block_on(async {
                let root = TempDir::new().unwrap();
                let dir = StateDir::from_path(root.path().join(STATE_DIR));
                let mut session = StoredSession::new(JOB_COMMAND, root.path().to_str().unwrap());
                session.save(&dir).unwrap();
                let tasks = BackgroundTasks::spawn(dir, session.id).await.unwrap();
                let scope = tasks.main_scope();
                let card = scope
                    .admit_shell(
                        ShellJobMetadata {
                            call_id: JOB_CALL.into(),
                            root_call_id: JOB_CALL.into(),
                            command: JOB_COMMAND.into(),
                            workdir: PROJECT.into(),
                            timeout_ms: JOB_TIMEOUT_MS,
                            mode: JOB_MODE.into(),
                            eta: None,
                        },
                        &SubagentHistoryStore::default(),
                        |cancel, _| async move {
                            cancel.cancelled().await;
                            ToolDoneEvent::error(JOB_CALL.into(), JOB_COMMAND)
                        },
                    )
                    .await
                    .unwrap();
                loop {
                    let revision = scope.revision();
                    if scope.status(&card.task_id).unwrap().state == JOB_RUNNING {
                        break;
                    }
                    scope.wait_for_change(revision).await.unwrap();
                }
                Self {
                    _root: root,
                    tasks,
                    session: session.id,
                    task_id: card.task_id,
                }
            })
        }

        /// Gives `ctx` the session's jobs, as the conversation's own context
        /// carries them.
        fn attach(&self, ctx: &mut ToolContext) {
            ctx.jobs = Some(self.tasks.main_scope());
            ctx.session_id = Some(SessionRef::from_id(self.session));
        }

        fn state(&self) -> String {
            self.tasks.status(&self.task_id).unwrap().state
        }
    }

    impl Drop for RunningJob {
        fn drop(&mut self) {
            let _ = smol::block_on(self.tasks.shutdown());
        }
    }

    #[test_case(json!({ACTION_FIELD: LIST_ACTION}) ; "list")]
    #[test_case(json!({ACTION_FIELD: STATUS_ACTION}) ; "status")]
    fn a_side_question_inspects_the_sessions_jobs(mut input: Value) {
        let job = RunningJob::start();
        if input[ACTION_FIELD] == STATUS_ACTION {
            input[TASK_ID_FIELD] = json!(job.task_id);
        }
        let mut fixture = Fixture::new(
            calling(TASK_CONTROL_TOOL_NAME, input, 0),
            PermissionMode::Ask,
        );
        job.attach(&mut fixture.ctx);
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();

        let (content, is_error) = result(&history);
        assert!(!is_error && content.contains(&job.task_id), "{content}");
        assert_eq!(job.state(), JOB_RUNNING);
    }

    fn steering(action: &str, task_id: &str) -> Value {
        let mut input = json!({ACTION_FIELD: action, TASK_ID_FIELD: task_id});
        if action == GUIDE_ACTION {
            input[GUIDE_MESSAGE_FIELD] = json!(FOLLOW_UP);
        }
        input
    }

    #[test_case(CANCEL_ACTION, false ; "cancel")]
    #[test_case(BACKGROUND_ACTION, false ; "background")]
    #[test_case(GUIDE_ACTION, false ; "guide")]
    #[test_case(CANCEL_ACTION, true ; "cancel_in_a_batch")]
    fn a_side_question_never_steers_a_job(action: &str, batched: bool) {
        let job = RunningJob::start();
        let control = steering(action, &job.task_id);
        let (tool, input) = match batched {
            true => (
                BATCH_TOOL_NAME,
                json!({"tool_calls": [{"tool": TASK_CONTROL_TOOL_NAME, "parameters": control}]}),
            ),
            false => (TASK_CONTROL_TOOL_NAME, control),
        };
        let mut fixture = Fixture::new(calling(tool, input, 0), PermissionMode::Yolo);
        job.attach(&mut fixture.ctx);
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();

        let (content, _) = result(&history);
        assert!(content.contains(READ_ONLY_TOOL_RESTRICTED), "{content}");
        assert_eq!(job.state(), JOB_RUNNING);
    }

    #[test_case(json!({COMMAND_FIELD: WRITE_ACTION, PATH_FIELD: NOTE, CONTENT_FIELD: ANSWER}) ; "write")]
    #[test_case(json!({COMMAND_FIELD: DELETE_ACTION, PATH_FIELD: NOTE}) ; "delete")]
    fn a_side_question_never_changes_a_memory_note(input: Value) {
        let fixture = Fixture::new(calling(MEMORY_TOOL_NAME, input, 0), PermissionMode::Yolo);
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();

        let (content, is_error) = result(&history);
        assert!(
            is_error && content.contains(READ_ONLY_TOOL_RESTRICTED),
            "{content}"
        );
    }

    #[test_case(json!({ACTION_FIELD: READ_ACTION}), true ; "read")]
    #[test_case(json!({ACTION_FIELD: WRITE_ACTION, CONTENT_FIELD: ANSWER}), false ; "write")]
    fn a_side_question_reads_the_plan_but_never_writes_it(input: Value, reads: bool) {
        let project = native::tests::tempdir();
        let plan = project.path().join(PLAN_FILE);
        PlanFile::new(plan.clone())
            .unwrap()
            .write(PLAN_BODY)
            .unwrap();
        let mut fixture = Fixture::new(calling(PLAN_TOOL_NAME, input, 0), PermissionMode::Yolo);
        fixture.ctx.task_environment = fixture
            .ctx
            .task_environment
            .set(PLAN_CWD, project.path().to_str().unwrap());
        fixture.prefix.plan = Some(PlanTarget::Local(plan.clone()));
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();

        let (content, is_error) = result(&history);
        assert_eq!(!is_error && content.contains(PLAN_BODY), reads, "{content}");
        assert_eq!(fs::read_to_string(&plan).unwrap(), PLAN_BODY);
    }

    #[test]
    fn a_side_question_never_compacts_publishes_or_admits_an_exchange() {
        let mut fixture = Fixture::new(
            calling(FILE_READ_TOOL_NAME, json!({}), NEAR_FULL),
            PermissionMode::Ask,
        );
        let store = ContextStore::new();
        fixture.ctx.context_publisher = Some(store.publisher(ContextKey::Main));
        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );

        assert_eq!(fixture.requests.lock().unwrap().len(), 2);
        let events = fixture.events();
        assert!(!events.iter().any(|event| matches!(
            event,
            AgentEvent::Compacting | AgentEvent::UserExchangeAdmitted { .. }
        )));
        assert!(store.latest(&ContextKey::Main).is_none());
        assert!(store.request_prefix(&ContextKey::Main).is_none());
    }

    #[test]
    fn each_request_is_billed_once_as_btw() {
        let fixture = Fixture::new(
            calling(FILE_READ_TOOL_NAME, json!({}), NEAR_FULL),
            PermissionMode::Ask,
        );
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();

        let events = fixture.events();
        let billed: Vec<(LedgerPurpose, u64)> = events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::ModelUsage { purpose, usage, .. } => Some((*purpose, usage.input)),
                _ => None,
            })
            .collect();
        assert_eq!(
            billed,
            [(LedgerPurpose::Btw, NEAR_FULL), (LedgerPurpose::Btw, 0)]
        );
        assert!(events.iter().all(|event| match event {
            AgentEvent::TurnComplete(turn) => turn.purpose == LedgerPurpose::Btw,
            _ => true,
        }));
    }

    #[test]
    fn the_token_cap_stops_a_run_that_would_go_on_and_still_bills_it() {
        let mut responses = calling(FILE_READ_TOOL_NAME, json!({}), 0);
        responses[0].usage.output = OVER_BUDGET;
        let fixture = Fixture::new(responses, PermissionMode::Ask);
        let mut history = forked();
        let error = fixture.ask(&mut history, QUESTION).unwrap_err();
        assert!(
            matches!(error, AsideError::OverBudget(Overrun::Tokens)),
            "{error}"
        );
        assert!(fixture.events().iter().any(|event| matches!(
            event,
            AgentEvent::ModelUsage {
                purpose: LedgerPurpose::Btw,
                ..
            }
        )));
    }

    #[test]
    fn an_answer_that_went_past_the_token_cap_is_still_the_answer() {
        let mut spent = answer();
        spent.usage.output = OVER_BUDGET;
        let fixture = Fixture::new(vec![spent], PermissionMode::Ask);
        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );
        assert_eq!(texts(history.as_slice()).last().unwrap(), ANSWER);
    }

    /// The conversation's prompt is what the side question was handed, so a
    /// cold cache spends none of its budget.
    #[test]
    fn the_forked_prompt_spends_none_of_the_budget() {
        let mut responses = calling(FILE_READ_TOOL_NAME, json!({}), OVER_BUDGET);
        responses[0].usage.cache_creation = OVER_BUDGET;
        let fixture = Fixture::new(responses, PermissionMode::Ask);
        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );
    }

    /// A response that makes `calls` reads, under ids of their own.
    fn reading(calls: usize) -> StreamResponse {
        let uses = (0..calls)
            .map(|index| {
                let id = format!("{CALL_ID}_{index}");
                ContentBlock::tool_use(&id, FILE_READ_TOOL_NAME, json!({PATH_FIELD: id}))
            })
            .collect();
        response(uses, StopReason::ToolUse, 0)
    }

    /// `spending`, then `calling_after` responses that each make one more
    /// read, then the answer.
    fn past_the_cap(spending: StreamResponse, calling_after: usize) -> Vec<StreamResponse> {
        let mut responses = vec![spending];
        responses.extend((0..calling_after).map(|index| {
            let id = match index {
                0 => CALL_ID.to_owned(),
                _ => format!("{CALL_ID}_after_{index}"),
            };
            let call = ContentBlock::tool_use(&id, FILE_READ_TOOL_NAME, json!({PATH_FIELD: id}));
            response(vec![call], StopReason::ToolUse, 0)
        }));
        responses.push(answer());
        responses
    }

    fn tool_starts(events: &[AgentEvent]) -> usize {
        events
            .iter()
            .filter(|event| matches!(event, AgentEvent::ToolStart(_)))
            .count()
    }

    #[test]
    fn a_call_past_the_cap_is_refused_and_the_answer_stands() {
        let fixture = Fixture::new(
            past_the_cap(reading(MAX_ASIDE_TOOL_CALLS), 1),
            PermissionMode::Ask,
        );
        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );
        assert_eq!(result(&history), (ASIDE_TOOLS_SPENT.to_owned(), true));
        assert_eq!(texts(history.as_slice()).last().unwrap(), ANSWER);
        assert_eq!(tool_starts(&fixture.events()), MAX_ASIDE_TOOL_CALLS);
    }

    #[test]
    fn a_run_that_goes_on_calling_past_the_cap_is_stopped() {
        let fixture = Fixture::new(
            past_the_cap(reading(MAX_ASIDE_TOOL_CALLS), MAX_CALLING_TURNS_AFTER_CAP),
            PermissionMode::Ask,
        );
        let mut history = forked();
        let error = fixture.ask(&mut history, QUESTION).unwrap_err();
        assert!(
            matches!(error, AsideError::OverBudget(Overrun::ToolCalls)),
            "{error}"
        );
    }

    fn over_the_token_cap() -> Vec<StreamResponse> {
        let mut responses = calling(FILE_READ_TOOL_NAME, json!({}), 0);
        responses[0].usage.output = OVER_BUDGET;
        responses
    }

    #[test_case(over_the_token_cap() ; "tokens")]
    #[test_case(past_the_cap(reading(MAX_ASIDE_TOOL_CALLS), MAX_CALLING_TURNS_AFTER_CAP) ; "tool_calls")]
    fn an_incognito_turn_runs_past_the_side_question_caps(responses: Vec<StreamResponse>) {
        let root = TempDir::new().unwrap();
        let expected_requests = responses.len();
        let fixture = Fixture::new(responses, PermissionMode::Yolo);
        let relay = Relay {
            ledger: Ledger {
                state: StateDir::from_path(root.path().join(STATE_DIR)),
                cwd: PROJECT.into(),
            },
            rx: fixture.events,
            events: &flume::unbounded().0,
            decisions: flume::unbounded().1,
            allows_yolo: true,
            steps: Mutex::new(None),
        };
        let mut history = History::default();
        let reply = smol::block_on(relay.answer(
            &fixture.ctx,
            &fixture.prefix,
            &mut history,
            QUESTION.into(),
        ))
        .unwrap();
        assert_eq!(reply, ANSWER);
        assert_eq!(fixture.requests.lock().unwrap().len(), expected_requests);
        assert!(!history.as_slice().iter().any(|message| {
            message.content.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { content, .. } if content == ASIDE_TOOLS_SPENT)
            })
        }));
    }

    #[test]
    fn each_host_call_of_a_snippet_counts_toward_the_call_cap() {
        install(Arc::new(CallingRunner {
            namespace: LOOKUP_NAMESPACE,
            method: LOOKUP_METHOD,
            times: MAX_ASIDE_TOOL_CALLS,
        }));
        let snippet = calling(CODE_TOOL_NAME, json!({"code": SNIPPET}), 0).remove(0);
        let mut fixture = Fixture::new(past_the_cap(snippet, 1), PermissionMode::Yolo);
        fixture.ctx.mcp = Some(recognised_stub_session(
            LOOKUP_SERVER,
            &[(LOOKUP_TOOL, true)],
            json!({"content": [{"type": "text", "text": LOOKUP_RESULT}]}),
        ));
        let mut history = forked();
        assert_eq!(
            fixture.ask(&mut history, QUESTION).unwrap(),
            DoneReason::EndTurn
        );
        let refused = history
            .as_slice()
            .iter()
            .flat_map(|message| &message.content)
            .filter(|block| {
                matches!(block, ContentBlock::ToolResult { content, .. } if content == ASIDE_TOOLS_SPENT)
            })
            .count();
        assert_eq!(refused, 1);
    }

    /// A re-auth reads the answer channel. The side question's own is
    /// closed, so it ends at once and the main chat's answer stays queued.
    #[test]
    fn a_side_question_never_takes_an_answer_meant_for_the_main_chat() {
        let mut fixture = Fixture::replying(
            VecDeque::from([
                Err(AgentError::api(AUTH_ERROR_STATUS, AUTH_ERROR_MESSAGE)),
                Ok(answer()),
            ]),
            PermissionMode::Ask,
        );
        let answers = Arc::new(crate::AnswerBroker::default());
        let main = smol::block_on(answers.ask(
            &fixture.ctx.event_tx,
            crate::types::QuestionEvent::default(),
        ));
        assert!(answers.answer(main.request_id(), MAIN_ANSWER.to_owned()));
        fixture.ctx.answers = Some(answers);
        let mut history = forked();

        let done = fixture.ask(&mut history, QUESTION);

        assert!(
            !matches!(done, Ok(DoneReason::EndTurn)),
            "the run must end unanswered"
        );
        assert_eq!(
            smol::block_on(main.recv_async()).as_deref(),
            Ok(MAIN_ANSWER)
        );
        assert_eq!(fixture.requests.lock().unwrap().len(), 1);
    }

    /// Decision spend queues on the permission manager the side question
    /// shares with the conversation, which books it, so none of it shows as
    /// the side question's.
    #[test]
    fn the_conversations_decision_spend_stays_queued() {
        let state = tempfile::tempdir().unwrap();
        let decisions = Decisions::new(
            DecisionsConfig::default(),
            &StateDir::from_path(state.path().to_owned()),
        )
        .unwrap();
        decisions.queue_spend(
            DECISION_PROVIDER,
            DECISION_MODEL,
            TokenUsage {
                input: DECISION_TOKENS,
                ..TokenUsage::default()
            },
        );
        let fixture = Fixture::new(vec![answer()], PermissionMode::Ask);
        fixture
            .ctx
            .permissions
            .set_decisions(Some(decisions.clone()));
        let mut history = forked();
        fixture.ask(&mut history, QUESTION).unwrap();

        assert!(!fixture.events().iter().any(|event| matches!(
            event,
            AgentEvent::ModelUsage {
                purpose: LedgerPurpose::Decision,
                ..
            }
        )));
        assert_eq!(decisions.take_spend().len(), 1);
    }

    /// Whether every call in `messages` has its result in the message after it.
    fn paired(messages: &[Message]) -> bool {
        messages.iter().enumerate().all(|(index, message)| {
            let answered: HashSet<&str> = messages
                .get(index + 1)
                .into_iter()
                .flat_map(|next| &next.content)
                .filter_map(|block| match block {
                    ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
                    _ => None,
                })
                .collect();
            message.tool_uses().all(|(id, _, _)| answered.contains(id))
        })
    }

    /// The relay stops the run, so the request after the call may already be
    /// out when the cap lands, and may take an answer of its own.
    fn over_the_cap_calling() -> Fixture {
        let mut responses = calling(FILE_READ_TOOL_NAME, json!({}), 0);
        responses[0].usage.output = OVER_BUDGET;
        responses.push(answer());
        Fixture::new(responses, PermissionMode::Ask)
    }

    fn calling_on_past_the_call_cap() -> Fixture {
        let mut responses =
            past_the_cap(reading(MAX_ASIDE_TOOL_CALLS), MAX_CALLING_TURNS_AFTER_CAP);
        responses.push(answer());
        Fixture::new(responses, PermissionMode::Ask)
    }

    fn out_of_turns() -> Fixture {
        let mut fixture = Fixture::new(
            vec![
                calling(FILE_READ_TOOL_NAME, json!({}), 0).remove(0),
                answer(),
                answer(),
            ],
            PermissionMode::Ask,
        );
        fixture.ctx.config.max_turns = Some(ONE_TURN);
        fixture
    }

    /// An answer that ended short of its turn is kept, and the follow-up
    /// after it still sends every call with its result.
    #[test_case(over_the_cap_calling ; "token_cap_after_a_call")]
    #[test_case(calling_on_past_the_call_cap ; "call_cap_after_calls")]
    #[test_case(out_of_turns ; "max_turns_after_a_call")]
    fn a_follow_up_after_an_unfinished_answer_sends_every_call_paired(setup: fn() -> Fixture) {
        let fixture = setup();
        let mut history = forked();
        let ended = fixture.ask(&mut history, QUESTION);
        assert!(!matches!(ended, Ok(DoneReason::EndTurn)), "{ended:?}");
        fixture.ask(&mut history, FOLLOW_UP).unwrap();

        let requests = fixture.requests.lock().unwrap();
        let follow_up = &requests.last().unwrap().messages;
        assert!(paired(follow_up), "{follow_up:?}");
        assert!(texts(follow_up).iter().any(|text| text == FOLLOW_UP));
    }
}
