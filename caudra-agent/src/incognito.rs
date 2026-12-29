use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, Mutex, PoisonError};

use caudra_config::{AgentConfig, ModelPolicy};
use caudra_providers::history::{HistoryItem, HistoryItemKind, validate_history_items};
use caudra_providers::{
    CacheKey, ContentBlock, HarnessNotice, Message, Role, ThinkingConfig, Timeouts,
};
use caudra_storage::StateDir;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::PermissionMode;
use caudra_storage::usage_ledger::LedgerPurpose;
use flume::{Receiver, Sender};
use futures_lite::future;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::instrument::WithSubscriber;
use tracing::subscriber::NoSubscriber;

use crate::agent::aside::{ASIDE_TOOLS, AsideQuestion, Conversation, message_text, run_read_only};
use crate::agent::budget::record_event;
use crate::context::RequestPrefix;
use crate::memory::compactor::Ledger;
use crate::permissions::{PermissionAnswer, PluginRuleStore};
use crate::tools::profile_policy::PLAN_TOOL_NAME;
use crate::tools::{
    TASK_CONTROL_TOOL_NAME, TOOL_OUTPUT_TOOL_NAME, ToolContext, ToolFilter, ToolRegistry,
};
use crate::{
    AgentEvent, CancelToken, DoneReason, Envelope, EventSender, History, McpHandle, RequestWait,
};

mod setup;

pub const VERSION: u32 = 2;
/// The version before chat steps, whose runs a node reports as text, thinking and tool names.
pub const TEXT_ONLY_VERSION: u32 = 1;
pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_QUESTION_BYTES: usize = 64 * 1024;
const MAX_EXCHANGES: usize = 128;
const MAX_CHAT_BYTES: usize = 64;
const MAX_EFFORT_BYTES: usize = 32;
const INVALID_REQUEST: &str = "This incognito request is invalid or uses an unsupported version.";
const TOO_LARGE: &str =
    "This chat reached its limit. Shorten the question or start a new incognito chat.";
const STOPPED: &str = "The answer stopped before it finished.";
const EMPTY_ANSWER: &str = "The model returned no answer.";
pub(crate) const REMINDER: &str = "<system-reminder>\n# Host mode contract\n\nThis is a standalone incognito chat. Answer using the project context and read-only tools. Do not change files, save memories, or start jobs. Files may have changed since earlier turns, so read them again when you need current evidence. Caudra records usage but does not save this conversation.\n</system-reminder>";

#[derive(Clone)]
pub struct Host {
    state: StateDir,
    registry: Arc<ToolRegistry>,
    model: Option<String>,
    effort: Option<String>,
    yolo: bool,
    pub config: AgentConfig,
    pub model_policy: Arc<ModelPolicy>,
    pub default_model: Option<String>,
    /// The effort every chat opens on, as `always_thinking` configures it.
    pub thinking: Option<ThinkingConfig>,
    pub mcp: Option<McpHandle>,
    pub timeouts: Timeouts,
    pub plugin_rules: Arc<PluginRuleStore>,
    pub max_permission_mode: Option<PermissionMode>,
    /// The space every chat works in, or its folder's when `None`.
    pub space: Option<SpaceId>,
}

impl Host {
    pub fn new(
        state: StateDir,
        registry: Arc<ToolRegistry>,
        config: AgentConfig,
        model_policy: Arc<ModelPolicy>,
    ) -> Self {
        Self {
            state,
            registry,
            model: None,
            effort: None,
            yolo: false,
            config,
            model_policy,
            default_model: None,
            thinking: None,
            mcp: None,
            timeouts: Timeouts::default(),
            plugin_rules: Arc::default(),
            max_permission_mode: None,
            space: None,
        }
    }

    pub fn registry(&self) -> &Arc<ToolRegistry> {
        &self.registry
    }

    /// Whether the node lets a chat run every call without asking.
    pub fn allows_yolo(&self) -> bool {
        allows_yolo(self.max_permission_mode.as_ref())
    }
}

/// Whether a node whose policy caps permissions at `cap` lets a chat run every call without asking.
pub fn allows_yolo(cap: Option<&PermissionMode>) -> bool {
    matches!(cap, None | Some(PermissionMode::Yolo))
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Exchange {
    pub question: String,
    pub answer: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    pub cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub question: String,
    /// The earlier questions and answers, from text-only requests.
    #[serde(default)]
    pub history: Vec<Exchange>,
    /// The earlier turns whole, as the last answer returned them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<HistoryItem>,
    /// Names the chat to the provider's prompt cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// The effort to answer at, as a session's effort option names it. None opens on the
    /// effort a new session would.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Runs every call without asking, where the node allows it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub yolo: bool,
    /// The space to work in, else the one of the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<SpaceId>,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl Request {
    pub fn validate(&self) -> Result<(), &'static str> {
        let stepped = self.version == VERSION;
        if ![VERSION, TEXT_ONLY_VERSION].contains(&self.version)
            || (stepped && !self.history.is_empty())
            || (!stepped
                && (!self.items.is_empty()
                    || self.chat.is_some()
                    || self.effort.is_some()
                    || self.yolo))
            || self
                .chat
                .as_ref()
                .is_some_and(|chat| chat.is_empty() || chat.len() > MAX_CHAT_BYTES)
            || self
                .effort
                .as_ref()
                .is_some_and(|effort| effort.is_empty() || effort.len() > MAX_EFFORT_BYTES)
            || validate_history_items(&self.items).is_err()
            || !Path::new(&self.cwd).is_absolute()
            || self.question.trim().is_empty()
            || self
                .history
                .iter()
                .any(|pair| pair.question.trim().is_empty() || pair.answer.trim().is_empty())
        {
            return Err(INVALID_REQUEST);
        }
        if self.history.len() > MAX_EXCHANGES
            || self.question.len() > MAX_QUESTION_BYTES
            || self
                .history
                .iter()
                .any(|pair| pair.question.len() > MAX_QUESTION_BYTES)
            || serde_json::to_vec(self).map_err(|_| INVALID_REQUEST)?.len() > MAX_REQUEST_BYTES
        {
            return Err(TOO_LARGE);
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    Text {
        text: String,
    },
    Thinking {
        text: String,
    },
    Tool {
        name: String,
    },
    Permission {
        id: String,
        tool: String,
        detail: String,
    },
    /// The permission `id` asked for no longer waits on an answer.
    Settled {
        id: String,
    },
    Usage {
        input: u64,
        output: u64,
        cost: Option<f64>,
    },
    Session {
        update: Value,
    },
    Event {
        notification: Value,
    },
    /// How much of the prompt the provider has read, for a chat drawn in this process. A socket
    /// client reads it as an `event`, and an older one fails its turn on a type it does not know.
    #[serde(skip)]
    Prefill {
        processed: u32,
        total: u32,
        cache: u32,
    },
    /// Where the request in flight stands, for a chat drawn in this process as [`Self::Prefill`]
    /// is.
    #[serde(skip)]
    RequestWait {
        wait: Option<Box<RequestWait>>,
    },
    Done {
        answer: String,
        /// The chat's turns so far, for the next request to send back.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        items: Vec<HistoryItem>,
    },
    Error {
        message: String,
    },
}

/// Draws a run's events as the steps of a chat.
pub trait Steps: Send {
    fn steps(&mut self, event: &AgentEvent) -> Vec<Update>;
}

pub struct Decision {
    pub id: String,
    pub allow: bool,
}

/// What the chat's page tells its running turn.
pub enum Control {
    Decision(Decision),
    /// Runs every later call without asking, or asks again. The node checks its policy first.
    Yolo(bool),
}

impl From<Decision> for Control {
    fn from(decision: Decision) -> Self {
        Self::Decision(decision)
    }
}

pub(crate) fn filter(ctx: &ToolContext) -> ToolFilter {
    let configured = ToolFilter::from_config(
        &ctx.config,
        &ctx.model,
        &[
            TASK_CONTROL_TOOL_NAME,
            PLAN_TOOL_NAME,
            TOOL_OUTPUT_TOOL_NAME,
        ],
    );
    ToolFilter::reads_among(ASIDE_TOOLS, &configured.intersect(&ctx.tool_ceiling))
}

/// Answers `request`, reporting its run through `steps`, else as text, thinking and tool names.
pub async fn run(
    host: Host,
    request: Request,
    events: Sender<Update>,
    decisions: Receiver<Control>,
    cancel: CancelToken,
    steps: Option<Box<dyn Steps>>,
) {
    let end = match start(host, request, &events, decisions, cancel, steps)
        .with_subscriber(NoSubscriber::default())
        .await
    {
        Ok((answer, items)) => Update::Done { answer, items },
        Err(message) => Update::Error { message },
    };
    let _ = events.send_async(end).await;
}

async fn start(
    mut host: Host,
    request: Request,
    events: &Sender<Update>,
    decisions: Receiver<Control>,
    cancel: CancelToken,
    steps: Option<Box<dyn Steps>>,
) -> Result<(String, Vec<HistoryItem>), String> {
    request.validate()?;
    let (tx, rx) = flume::unbounded();
    let ledger = Ledger {
        state: host.state.clone(),
        cwd: request.cwd.clone(),
    };
    host.model = request.model;
    host.effort = request.effort;
    host.yolo = request.yolo;
    host.space = request.space.or(host.space);
    let allows_yolo = host.allows_yolo();
    let (ctx, prefix) = setup::prepare(
        host,
        Path::new(&request.cwd),
        request.chat.as_deref().map(CacheKey::incognito),
        EventSender::new(tx, 0),
        cancel,
    )
    .await?;
    let stepped = request.version == VERSION;
    let mut history = if stepped {
        let mut items = request.items;
        for item in &mut items {
            detach(item);
            distrust(item);
        }
        History::restored(items).map_err(|_| INVALID_REQUEST.to_owned())?
    } else {
        History::new(exchanged(request.history))
    };
    let relay = Relay {
        ledger,
        rx,
        events,
        decisions,
        allows_yolo,
        steps: Mutex::new(steps),
    };
    let answer = relay
        .answer(&ctx, &prefix, &mut history, request.question)
        .await?;
    let items = if stepped {
        let mut items = history.active_items().to_vec();
        items.iter_mut().for_each(detach);
        items
    } else {
        Vec::new()
    };
    Ok((answer, items))
}

fn exchanged(history: Vec<Exchange>) -> Vec<Message> {
    history
        .into_iter()
        .flat_map(|pair| {
            [
                Message::user(pair.question),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text { text: pair.answer }],
                    ..Message::default()
                },
            ]
        })
        .collect()
}

/// Drops what `item` names in the node's stores, which a page that sends it back must not reach.
fn detach(item: &mut HistoryItem) {
    match &mut item.kind {
        HistoryItemKind::User {
            images,
            retained_output_refs,
            documents,
            ..
        } => {
            images.clear();
            retained_output_refs.clear();
            documents.clear();
        }
        HistoryItemKind::AssistantText {
            retained_output_refs,
            retained_subagent_ids,
            ..
        } => {
            retained_output_refs.clear();
            retained_subagent_ids.clear();
        }
        HistoryItemKind::ToolResult {
            output_ref,
            images,
            documents,
            ..
        } => {
            *output_ref = None;
            images.clear();
            documents.clear();
        }
        HistoryItemKind::Reasoning { .. } | HistoryItemKind::ToolCall { .. } => {}
    }
}

/// Drops what would give text from the page the harness's voice: every origin but this chat's
/// own host contract, which a node puts in its first turn.
fn distrust(item: &mut HistoryItem) {
    let HistoryItemKind::User {
        text,
        steering,
        task_event,
        hook_event,
        autopilot_event,
        peer_event,
        harness_notice,
        ..
    } = &mut item.kind
    else {
        return;
    };
    if !(*harness_notice == Some(HarnessNotice::HostContract) && text == REMINDER) {
        *harness_notice = None;
    }
    *steering = None;
    *task_event = None;
    *hook_event = None;
    *autopilot_event = None;
    *peer_event = None;
}

pub(crate) struct Relay<'a> {
    pub(crate) ledger: Ledger,
    pub(crate) rx: Receiver<Envelope>,
    pub(crate) events: &'a Sender<Update>,
    pub(crate) decisions: Receiver<Control>,
    pub(crate) allows_yolo: bool,
    pub(crate) steps: Mutex<Option<Box<dyn Steps>>>,
}

impl Relay<'_> {
    pub(crate) async fn answer(
        &self,
        ctx: &ToolContext,
        prefix: &RequestPrefix,
        history: &mut History,
        question: String,
    ) -> Result<String, String> {
        let reason = {
            let run = run_read_only(
                ctx,
                ctx.call_ids.fresh(),
                prefix,
                history,
                AsideQuestion::text(question),
                Conversation::Incognito,
            );
            let decide = async {
                while let Ok(control) = self.decisions.recv_async().await {
                    match control {
                        Control::Decision(Decision { id, allow }) => {
                            let answer = if allow {
                                PermissionAnswer::AllowOnce
                            } else {
                                PermissionAnswer::Deny
                            };
                            ctx.permissions.answer(&id, answer);
                        }
                        Control::Yolo(true) if self.allows_yolo => {
                            ctx.permissions.set_session_mode(Some(PermissionMode::Yolo))
                        }
                        Control::Yolo(true) => {}
                        Control::Yolo(false) => {
                            ctx.permissions.set_session_mode(Some(PermissionMode::Ask))
                        }
                    }
                }
                future::pending().await
            };
            let mut running = pin!(future::or(run, decide));
            loop {
                let next = async { Err(self.rx.recv_async().await) };
                let finish = async { Ok(running.as_mut().await) };
                match future::or(finish, next).await {
                    Ok(reason) => break reason,
                    Err(Ok(envelope)) => self.forward(envelope.event).await,
                    Err(Err(_)) => return Err(STOPPED.into()),
                }
            }
        };
        for envelope in self.rx.try_iter() {
            self.forward(envelope.event).await;
        }
        match reason {
            Ok(DoneReason::EndTurn | DoneReason::Refusal) => history
                .as_slice()
                .last()
                .filter(|msg| msg.role == Role::Assistant)
                .and_then(message_text)
                .ok_or_else(|| history.refusal().unwrap_or(EMPTY_ANSWER).into()),
            Ok(_) => Err(STOPPED.into()),
            Err(error) => Err(error.to_string()),
        }
    }

    async fn forward(&self, event: AgentEvent) {
        let stepped = self
            .steps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_mut()
            .map(|steps| steps.steps(&event));
        let stepping = stepped.is_some();
        let mut updates = stepped.unwrap_or_else(|| text_only(&event).into_iter().collect());
        match &event {
            AgentEvent::PermissionRequest(req) | AgentEvent::PermissionRequestUpdated(req) => {
                updates.push(Update::Permission {
                    id: req.id.clone(),
                    tool: req.tool.to_string(),
                    detail: format!(
                        "{}\n{}\n{}",
                        req.presentation.action, req.presentation.risk_summary, req.input
                    ),
                });
            }
            AgentEvent::PermissionRequestResolved { request_id, .. } if stepping => {
                updates.push(Update::Settled {
                    id: request_id.clone(),
                });
            }
            AgentEvent::ModelUsage {
                usage,
                cost,
                purpose: LedgerPurpose::Incognito,
                ..
            } => {
                record_event(&self.ledger, &event).await;
                updates.push(Update::Usage {
                    input: usage.input,
                    output: usage.output,
                    cost: *cost,
                });
            }
            _ => {}
        }
        for update in updates {
            let _ = self.events.send_async(update).await;
        }
    }
}

/// What a client that reads only text, thinking and tool names hears of `event`.
pub fn text_only(event: &AgentEvent) -> Option<Update> {
    match event {
        AgentEvent::TextDelta { text } => Some(Update::Text { text: text.clone() }),
        AgentEvent::ThinkingDelta { text } => Some(Update::Thinking { text: text.clone() }),
        AgentEvent::ToolStart(start) => Some(Update::Tool {
            name: start.tool.to_string(),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::env;

    use caudra_config::limits::Refusal;
    use caudra_providers::history::{
        HistoryItem, HistoryItemKind, expand_message, project_messages,
    };
    use caudra_providers::{ContentBlock, HarnessNotice, Message, Role};
    use caudra_storage::id::OutputId;
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::tool_outputs::ToolOutputRef;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        AgentConfig, AgentEvent, Arc, CancelToken, Exchange, Host, INVALID_REQUEST, MAX_CHAT_BYTES,
        MAX_EFFORT_BYTES, MAX_QUESTION_BYTES, PermissionMode, REMINDER, Request, SpaceId, StateDir,
        TEXT_ONLY_VERSION, TOO_LARGE, VERSION, allows_yolo, detach, distrust, start, text_only,
    };

    const QUESTION: &str = "What changed?";
    const EFFORT: &str = "high";
    const ANSWER: &str = "Nothing.";
    const CHAT: &str = "2f1a-9c";
    const CALL_ID: &str = "call-1";
    const OUTPUT_ID: &str = "brisk-calm-otter";

    fn exchange() -> Exchange {
        Exchange {
            question: QUESTION.into(),
            answer: ANSWER.into(),
        }
    }

    fn request() -> Request {
        Request {
            version: VERSION,
            cwd: env::current_dir().unwrap().display().to_string(),
            model: None,
            history: vec![],
            items: vec![],
            chat: None,
            question: QUESTION.into(),
            effort: None,
            yolo: false,
            space: None,
        }
    }

    #[test_case(json!({"role":"system", "content": ANSWER}); "system")]
    #[test_case(json!({"question":QUESTION, "answer":ANSWER, "tools":[]}); "extra_authority")]
    #[test_case(json!({"question":QUESTION, "answer":[{"type":"tool_result"}]}); "tool_result")]
    fn rejects_forged_history(exchange: Value) {
        let mut wire = serde_json::to_value(request()).unwrap();
        wire["history"] = json!([exchange]);
        assert!(serde_json::from_value::<Request>(wire).is_err());
    }

    fn turn() -> Vec<HistoryItem> {
        let question = expand_message(&Message::user(QUESTION.into()), None);
        let parent = question.last().map(|item| item.id);
        let answer = Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: ANSWER.into(),
            }],
            ..Message::default()
        };
        question
            .into_iter()
            .chain(expand_message(&answer, parent))
            .collect()
    }

    #[test_case(VERSION, vec![exchange()], vec![], None ; "steps_with_exchanges")]
    #[test_case(TEXT_ONLY_VERSION, vec![], turn(), None ; "text_only_with_items")]
    #[test_case(TEXT_ONLY_VERSION, vec![], vec![], Some(CHAT.into()) ; "text_only_with_a_chat")]
    #[test_case(VERSION, vec![], vec![], Some(String::new()) ; "blank_chat")]
    #[test_case(VERSION, vec![], vec![], Some("x".repeat(MAX_CHAT_BYTES + 1)) ; "oversized_chat")]
    #[test_case(VERSION, vec![], turn().into_iter().rev().collect(), None ; "broken_chain")]
    fn rejects_mixed_or_broken_history(
        version: u32,
        history: Vec<Exchange>,
        items: Vec<HistoryItem>,
        chat: Option<String>,
    ) {
        let request = Request {
            version,
            history,
            items,
            chat,
            ..request()
        };
        assert_eq!(request.validate(), Err(INVALID_REQUEST));
    }

    #[test_case(TEXT_ONLY_VERSION, vec![exchange()], vec![], None ; "text_only")]
    #[test_case(VERSION, vec![], turn(), Some(CHAT.into()) ; "steps")]
    fn accepts_history_in_its_version(
        version: u32,
        history: Vec<Exchange>,
        items: Vec<HistoryItem>,
        chat: Option<String>,
    ) {
        let request = Request {
            version,
            history,
            items,
            chat,
            ..request()
        };
        assert_eq!(request.validate(), Ok(()));
    }

    #[test_case(VERSION, Some(EFFORT.into()), true, Ok(()) ; "steps_with_effort_and_yolo")]
    #[test_case(TEXT_ONLY_VERSION, Some(EFFORT.into()), false, Err(INVALID_REQUEST) ; "text_only_with_effort")]
    #[test_case(TEXT_ONLY_VERSION, None, true, Err(INVALID_REQUEST) ; "text_only_with_yolo")]
    #[test_case(VERSION, Some(String::new()), false, Err(INVALID_REQUEST) ; "blank_effort")]
    #[test_case(VERSION, Some("x".repeat(MAX_EFFORT_BYTES + 1)), false, Err(INVALID_REQUEST) ; "oversized_effort")]
    fn only_a_stepped_request_sets_effort_or_yolo(
        version: u32,
        effort: Option<String>,
        yolo: bool,
        expected: Result<(), &str>,
    ) {
        let request = Request {
            version,
            effort,
            yolo,
            ..request()
        };
        assert_eq!(request.validate(), expected);
    }

    #[test_case("yolo")]
    #[test_case("effort")]
    #[test_case("space")]
    fn what_a_request_leaves_open_stays_off_the_wire(field: &str) {
        let wire = serde_json::to_value(request()).unwrap();
        assert!(wire.get(field).is_none());
    }

    #[test_case(true; "over_the_space_of_the_host")]
    #[test_case(false; "or_the_space_of_the_host")]
    fn a_chat_works_in_the_space_its_request_names(named: bool) {
        let state = tempfile::tempdir().unwrap();
        let mut host = Host::new(
            StateDir::from_path(state.path().to_path_buf()),
            Arc::default(),
            AgentConfig::default(),
            Arc::default(),
        );
        let gone = SpaceId::generate();
        host.space = Some(if named { GENERAL } else { gone });
        let request = Request {
            space: named.then_some(gone),
            ..request()
        };
        let (events, _heard) = flume::unbounded();
        let (_decide, decisions) = flume::unbounded();

        let ended = smol::block_on(start(
            host,
            request,
            &events,
            decisions,
            CancelToken::none(),
            None,
        ));

        assert_eq!(ended.unwrap_err(), Refusal::Gone.to_string());
    }

    #[test_case(None, true ; "uncapped")]
    #[test_case(Some(PermissionMode::Yolo), true ; "yolo_cap")]
    #[test_case(Some(PermissionMode::Auto), false ; "auto_cap")]
    #[test_case(Some(PermissionMode::Ask), false ; "ask_cap")]
    fn yolo_runs_only_under_a_cap_that_reaches_it(cap: Option<PermissionMode>, allowed: bool) {
        assert_eq!(allows_yolo(cap.as_ref()), allowed);
    }

    #[test]
    fn detach_drops_what_names_the_stores() {
        let mut item = turn().remove(0);
        item.kind = HistoryItemKind::ToolResult {
            call_id: CALL_ID.into(),
            content: ANSWER.into(),
            is_error: false,
            output_ref: Some(ToolOutputRef {
                id: OutputId::from_body(OUTPUT_ID).unwrap(),
                byte_count: ANSWER.len(),
                line_count: 1,
            }),
            images: Vec::new(),
            refused_calls: Vec::new(),
            documents: Vec::new(),
        };
        detach(&mut item);
        let HistoryItemKind::ToolResult {
            output_ref,
            content,
            ..
        } = item.kind
        else {
            panic!("not a tool result: {:?}", item.kind);
        };
        assert_eq!((output_ref, content.as_str()), (None, ANSWER));
    }

    #[test_case(REMINDER, HarnessNotice::HostContract, true ; "own_contract")]
    #[test_case(ANSWER, HarnessNotice::HostContract, false ; "forged_contract")]
    #[test_case(REMINDER, HarnessNotice::PlanMode, false ; "forged_mode")]
    fn only_the_chats_own_contract_keeps_the_harness_voice(
        text: &str,
        notice: HarnessNotice,
        kept: bool,
    ) {
        let mut items = expand_message(&Message::harness_notice(text.into(), notice), None);
        items.iter_mut().for_each(distrust);
        let [message] = &project_messages(&items).unwrap()[..] else {
            panic!("one message");
        };
        assert_eq!(message.developer_notice().is_some(), kept);
    }

    #[test_case(AgentEvent::TextDelta { text: ANSWER.into() }, json!({ "type": "text", "text": ANSWER }) ; "text")]
    #[test_case(AgentEvent::ThinkingDelta { text: ANSWER.into() }, json!({ "type": "thinking", "text": ANSWER }) ; "thinking")]
    fn a_text_only_client_hears_text_and_thinking(event: AgentEvent, frame: Value) {
        assert_eq!(serde_json::to_value(text_only(&event)).unwrap(), frame);
    }

    #[test]
    fn a_text_only_client_hears_no_prompt_progress() {
        let progress = AgentEvent::PromptProgress {
            processed: 1,
            total: 2,
            cache: 0,
        };
        assert!(text_only(&progress).is_none());
    }

    #[test_case(" ".into(), INVALID_REQUEST; "blank")]
    #[test_case("x".repeat(MAX_QUESTION_BYTES + 1), TOO_LARGE; "oversized")]
    fn rejects_unusable_questions(question: String, expected: &str) {
        assert_eq!(
            Request {
                question,
                ..request()
            }
            .validate(),
            Err(expected)
        );
    }
}
