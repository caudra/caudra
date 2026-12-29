use std::collections::{BTreeMap, HashSet};
use std::io::{self, ErrorKind, Write};

use base64::prelude::BASE64_STANDARD;
use base64::read::DecoderReader;
use flume::{Receiver, Sender};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tracing::warn;

use crate::model::{
    Billing, Model, ModelFamily, ModelInfo, ModelPricing, ThinkingSupport, TokenUsage,
};
use crate::provider::{BoxFuture, Provider};
use crate::{
    AgentError, CacheKey, ContentBlock, ImageMediaType, ImageSource, InvalidToolInput, Message,
    ProviderEvent, ReasoningTransport, RequestOptions, Role, StopReason, StreamResponse,
    ThinkingConfig, ToolNameAliases,
};

pub mod meter;

pub const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_ANSWER_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_EVENT_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_TOOLS: usize = 512;
pub const MAX_IMAGES: usize = 100;
const MAX_NAME_BYTES: usize = 128;
const MAX_ID_BYTES: usize = 256;
const MAX_EFFORT_BYTES: usize = 32;
const CONTEXT_OVERFLOW: &str = "prompt is too long for the hub's model";
const MODEL_UNAVAILABLE: &str = "model is not available on the hub";
const STREAM_ENDED: &str =
    "The connection to the hub ended before the model replied. Check usage before trying again.";
const USER_ROLE: &str = "user";
const ASSISTANT_ROLE: &str = "assistant";

pub trait Transport: Send + Sync {
    fn send(&self, request: Request) -> BoxFuture<'_, Result<Receiver<Event>, AgentError>>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProtocolError {
    #[error("this computer can only use {selected}")]
    ModelMismatch { selected: String },
    #[error("the model request is over {MAX_REQUEST_BYTES} bytes")]
    RequestTooLarge,
    #[error("the hub sent an event over its size limit")]
    EventTooLarge,
    #[error("the model request has no messages")]
    NoMessages,
    #[error("the model request declares more than {MAX_TOOLS} tools")]
    TooManyTools,
    #[error("the model request carries more than {MAX_IMAGES} images")]
    TooManyImages,
    #[error(
        "a tool definition has a field other than name, description, input_schema and input_examples"
    )]
    ToolShape,
    #[error("two tool definitions share a name")]
    DuplicateTool,
    #[error("a tool name or call ID is empty, too long, or holds whitespace or control characters")]
    InvalidName,
    #[error("{block} content cannot appear in a message from the {role}")]
    Misplaced {
        role: &'static str,
        block: &'static str,
    },
    #[error("a computer model cannot read PDF documents")]
    Documents,
    #[error("an image was not loaded before the request")]
    ImageNotLoaded,
    #[error("image data is not base64")]
    ImageData,
    #[error("the hub's model does not accept images")]
    Vision,
    #[error("the thinking effort level is not a valid level name")]
    Effort,
}

impl ProtocolError {
    fn refusal(&self) -> Refusal {
        match self {
            Self::ModelMismatch { .. } | Self::Documents | Self::Vision | Self::ImageNotLoaded => {
                Refusal::Unsupported
            }
            _ => Refusal::Invalid,
        }
    }
}

impl From<ProtocolError> for AgentError {
    fn from(error: ProtocolError) -> Self {
        Self::Config {
            message: error.to_string(),
        }
    }
}

/// The model the hub picked for a turn, as much of it as the guest needs to build requests. The
/// guest never learns the account, the endpoint or the price.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selected {
    pub spec: String,
    pub context_window: u32,
    pub max_output_tokens: u32,
    pub vision: bool,
    pub tool_examples: bool,
    pub reasoning: ReasoningTransport,
}

impl Selected {
    pub fn model(&self) -> Option<Model> {
        let (provider, id) = self
            .spec
            .split_once('/')
            .filter(|(provider, id)| !provider.is_empty() && !id.is_empty())?;
        (self.context_window > 0 && self.max_output_tokens > 0).then(|| Model {
            model_revision: 0,
            manifest: None,
            entry: None,
            id: id.to_owned(),
            provider: provider.into(),
            family: ModelFamily::Generic,
            supports_tool_examples_override: Some(self.tool_examples),
            thinking_override: Some(ThinkingSupport::No),
            supports_vision_override: Some(self.vision),
            supports_cache_breakpoints_override: None,
            supports_pdf: false,
            pricing: ModelPricing::ZERO,
            dated_rates: None,
            discovered_free: false,
            catalog_free: false,
            max_output_tokens: Some(self.max_output_tokens),
            context_window: self.context_window,
            window_excludes_output: false,
            thinking_fields: None,
            reasoning_options: Default::default(),
            billing: Billing::Api,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub model: String,
    pub system: String,
    pub messages: Vec<Turn>,
    pub tools: Vec<Tool>,
    pub thinking: Thinking,
    pub fast: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub role: Role,
    pub content: Vec<Block>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Block {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        signature: Option<String>,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        is_error: bool,
    },
    Image {
        media_type: ImageMediaType,
        data: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub input_schema: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_examples: Option<Vec<Value>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum Thinking {
    Off,
    Adaptive,
    Effort { level: String },
    Budget { tokens: u32 },
}

#[derive(Debug, Clone)]
pub struct Call {
    pub messages: Vec<Message>,
    pub system: String,
    pub tools: Value,
    pub options: RequestOptions,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    ResponseHead,
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ThinkingProgress {
        estimated_tokens: Option<u64>,
    },
    ThinkingBoundary,
    ToolUseStart {
        id: String,
        name: String,
    },
    ToolInputDelta {
        id: String,
        delta: String,
    },
    ToolInputReady {
        id: String,
        name: String,
        input: Value,
        invalid: Option<InvalidInput>,
    },
    PromptProgress {
        processed: u32,
        total: u32,
        cache: u32,
    },
    Done {
        answer: Answer,
    },
    Failed {
        failure: Failure,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub content: Vec<Block>,
    pub usage: TokenUsage,
    pub stop_reason: Option<StopReason>,
    pub invalid_tool_inputs: BTreeMap<String, InvalidInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvalidInput {
    pub raw: String,
    pub complete: bool,
    pub clipped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Failure {
    Rejected,
    ContextOverflow,
    ModelUnavailable,
    RateLimited,
    Unavailable,
    Unreachable,
    Timeout,
    Cancelled,
    Refused { reason: Refusal },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    Denied,
    Invalid,
    Unsupported,
    ProviderAuth,
    Billing,
    Internal,
}

impl Refusal {
    pub const fn message(&self) -> &'static str {
        match self {
            Self::Denied => "The hub declined this model request.",
            Self::Invalid => "The hub refused a malformed model request.",
            Self::Unsupported => "The hub's model cannot take this request.",
            Self::ProviderAuth => {
                "The hub's provider rejected its credentials. Sign in to the provider again on the hub."
            }
            Self::Billing => "The hub's provider account has no credit or usage left.",
            Self::Internal => "The hub could not complete the model request.",
        }
    }
}

pub struct ComputerProvider<T> {
    transport: T,
    selected: String,
    reasoning: ReasoningTransport,
}

impl<T: Transport> ComputerProvider<T> {
    pub fn new(transport: T, selected: impl Into<String>, reasoning: ReasoningTransport) -> Self {
        Self {
            transport,
            selected: selected.into(),
            reasoning,
        }
    }

    async fn stream(
        &self,
        request: Request,
        event_tx: &Sender<ProviderEvent>,
    ) -> Result<StreamResponse, AgentError> {
        let events = self
            .transport
            .send(request)
            .await
            .map_err(|error| Failure::from(&error))?;
        while let Ok(event) = events.recv_async().await {
            event.validate()?;
            let provider_event = match event {
                Event::Done { answer } => return Ok(answer.into_response()),
                Event::Failed { failure } => return Err(failure.into()),
                Event::ResponseHead => ProviderEvent::ResponseHead,
                Event::TextDelta { text } => ProviderEvent::TextDelta { text },
                Event::ThinkingDelta { text } => ProviderEvent::ThinkingDelta { text },
                Event::ThinkingProgress { estimated_tokens } => {
                    ProviderEvent::ThinkingProgress { estimated_tokens }
                }
                Event::ThinkingBoundary => ProviderEvent::ThinkingBoundary,
                Event::ToolUseStart { id, name } => ProviderEvent::ToolUseStart {
                    id,
                    name,
                    source_ordinal: None,
                },
                Event::ToolInputDelta { id, delta } => ProviderEvent::ToolInputDelta { id, delta },
                Event::ToolInputReady {
                    id,
                    name,
                    input,
                    invalid,
                } => ProviderEvent::ToolInputReady {
                    id,
                    name,
                    input,
                    invalid_input: invalid.map(Into::into),
                },
                Event::PromptProgress {
                    processed,
                    total,
                    cache,
                } => ProviderEvent::PromptProgress {
                    processed,
                    total,
                    cache,
                },
            };
            event_tx.send_async(provider_event).await?;
        }
        Err(AgentError::Config {
            message: STREAM_ENDED.into(),
        })
    }
}

impl<T: Transport> Provider for ComputerProvider<T> {
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a Sender<ProviderEvent>,
        opts: RequestOptions,
        _cache_key: Option<&'a CacheKey>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            if model.spec() != self.selected {
                return Err(ProtocolError::ModelMismatch {
                    selected: self.selected.clone(),
                }
                .into());
            }
            let request = Request::new(model, messages, system, tools, &opts)?;
            self.stream(request, event_tx).await
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        let id = self
            .selected
            .split_once('/')
            .map_or(self.selected.as_str(), |(_, id)| id)
            .to_owned();
        Box::pin(async move { Ok(vec![ModelInfo::id_only(id)]) })
    }

    fn reasoning_transport(&self, _model: &Model) -> ReasoningTransport {
        self.reasoning
    }
}

impl Request {
    pub fn new(
        model: &Model,
        messages: &[Message],
        system: &str,
        tools: &Value,
        opts: &RequestOptions,
    ) -> Result<Self, ProtocolError> {
        let tools = match tools {
            Value::Null => Vec::new(),
            tools => Vec::<Tool>::deserialize(tools).map_err(|_| ProtocolError::ToolShape)?,
        };
        let request = Self {
            model: model.spec(),
            system: system.to_owned(),
            messages: messages
                .iter()
                .map(Turn::try_from)
                .collect::<Result<_, _>>()?,
            tools,
            thinking: Thinking::from(&opts.thinking),
            fast: opts.fast,
        };
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if !fits(self, MAX_REQUEST_BYTES) {
            return Err(ProtocolError::RequestTooLarge);
        }
        if self.messages.is_empty() {
            return Err(ProtocolError::NoMessages);
        }
        if self.tools.len() > MAX_TOOLS {
            return Err(ProtocolError::TooManyTools);
        }
        let mut names = HashSet::with_capacity(self.tools.len());
        for tool in &self.tools {
            check_name(&tool.name, MAX_NAME_BYTES)?;
            if !names.insert(tool.name.as_str()) {
                return Err(ProtocolError::DuplicateTool);
            }
        }
        for turn in &self.messages {
            for block in &turn.content {
                block.check(&turn.role)?;
            }
        }
        if self.image_count() > MAX_IMAGES {
            return Err(ProtocolError::TooManyImages);
        }
        self.thinking.config().map(drop)
    }

    pub fn into_call(self, model: &Model, purpose: &'static str) -> Result<Call, ProtocolError> {
        self.validate()?;
        let selected = model.spec();
        if self.model != selected {
            return Err(ProtocolError::ModelMismatch { selected });
        }
        if self.image_count() > 0 && !model.supports_vision() {
            return Err(ProtocolError::Vision);
        }
        let options = RequestOptions {
            thinking: self.thinking.config()?,
            fast: self.fast,
            purpose: Some(purpose),
            ..RequestOptions::default()
        }
        .clamped(model);
        Ok(Call {
            messages: self.messages.into_iter().map(Message::from).collect(),
            system: self.system,
            tools: Value::Array(self.tools.into_iter().map(Tool::into_definition).collect()),
            options,
        })
    }

    fn image_count(&self) -> usize {
        self.messages
            .iter()
            .flat_map(|turn| &turn.content)
            .filter(|block| matches!(block, Block::Image { .. }))
            .count()
    }
}

impl TryFrom<&Message> for Turn {
    type Error = ProtocolError;

    fn try_from(message: &Message) -> Result<Self, Self::Error> {
        if !message.documents.is_empty() || !message.tool_result_documents.is_empty() {
            return Err(ProtocolError::Documents);
        }
        Ok(Self {
            role: message.role.clone(),
            content: message
                .content
                .iter()
                .map(Block::try_from)
                .collect::<Result<_, _>>()?,
        })
    }
}

impl From<Turn> for Message {
    fn from(turn: Turn) -> Self {
        Self {
            role: turn.role,
            content: turn.content.into_iter().map(ContentBlock::from).collect(),
            ..Self::default()
        }
    }
}

impl Block {
    fn label(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::Thinking { .. } => "thinking",
            Self::RedactedThinking { .. } => "redacted thinking",
            Self::ToolUse { .. } => "tool call",
            Self::ToolResult { .. } => "tool result",
            Self::Image { .. } => "image",
        }
    }

    fn check(&self, role: &Role) -> Result<(), ProtocolError> {
        let placed = match self {
            Self::Text { .. } => true,
            Self::Thinking { .. } | Self::RedactedThinking { .. } | Self::ToolUse { .. } => {
                *role == Role::Assistant
            }
            Self::ToolResult { .. } | Self::Image { .. } => *role == Role::User,
        };
        if !placed {
            return Err(ProtocolError::Misplaced {
                role: match role {
                    Role::User => USER_ROLE,
                    Role::Assistant => ASSISTANT_ROLE,
                },
                block: self.label(),
            });
        }
        match self {
            Self::ToolUse { id, name, .. } => {
                check_name(id, MAX_ID_BYTES)?;
                check_name(name, MAX_NAME_BYTES)
            }
            Self::ToolResult { tool_use_id, .. } => check_name(tool_use_id, MAX_ID_BYTES),
            Self::Image { data, .. } if !is_base64(data) => Err(ProtocolError::ImageData),
            _ => Ok(()),
        }
    }
}

impl TryFrom<&ContentBlock> for Block {
    type Error = ProtocolError;

    fn try_from(block: &ContentBlock) -> Result<Self, Self::Error> {
        Ok(match block {
            ContentBlock::Text { text } => Self::Text { text: text.clone() },
            ContentBlock::Thinking {
                thinking,
                signature,
                ..
            } => Self::Thinking {
                thinking: thinking.clone(),
                signature: signature.clone(),
            },
            ContentBlock::RedactedThinking { data } => {
                Self::RedactedThinking { data: data.clone() }
            }
            ContentBlock::ToolUse {
                id, name, input, ..
            } => Self::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
            },
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => Self::ToolResult {
                tool_use_id: tool_use_id.clone(),
                content: content.clone(),
                is_error: *is_error,
            },
            ContentBlock::Image { source } => Self::Image {
                media_type: source.media_type,
                data: source
                    .data()
                    .ok_or(ProtocolError::ImageNotLoaded)?
                    .to_string(),
            },
        })
    }
}

impl From<Block> for ContentBlock {
    fn from(block: Block) -> Self {
        match block {
            Block::Text { text } => Self::Text { text },
            Block::Thinking {
                thinking,
                signature,
            } => Self::thinking(thinking, signature),
            Block::RedactedThinking { data } => Self::RedactedThinking { data },
            Block::ToolUse { id, name, input } => Self::tool_use(id, name, input),
            Block::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Self::ToolResult {
                tool_use_id,
                content,
                is_error,
                output_ref: None,
            },
            Block::Image { media_type, data } => Self::Image {
                source: ImageSource::new(media_type, data.into()),
            },
        }
    }
}

impl Tool {
    fn into_definition(self) -> Value {
        let mut definition = json!({
            "name": self.name,
            "description": self.description,
            "input_schema": self.input_schema,
        });
        if let Some(examples) = self.input_examples {
            definition["input_examples"] = Value::Array(examples);
        }
        definition
    }
}

impl From<&ThinkingConfig> for Thinking {
    fn from(config: &ThinkingConfig) -> Self {
        match config {
            ThinkingConfig::Off => Self::Off,
            ThinkingConfig::Adaptive => Self::Adaptive,
            ThinkingConfig::Effort(level) => Self::Effort {
                level: level.to_string(),
            },
            ThinkingConfig::Budget(tokens) => Self::Budget { tokens: *tokens },
        }
    }
}

impl Thinking {
    fn config(&self) -> Result<ThinkingConfig, ProtocolError> {
        Ok(match self {
            Self::Off => ThinkingConfig::Off,
            Self::Adaptive => ThinkingConfig::Adaptive,
            Self::Effort { level } if is_level(level) => {
                ThinkingConfig::Effort(level.as_str().into())
            }
            Self::Effort { .. } => return Err(ProtocolError::Effort),
            Self::Budget { tokens } => ThinkingConfig::Budget(*tokens),
        })
    }
}

impl Event {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::Failed { .. })
    }

    pub fn validate(&self) -> Result<(), ProtocolError> {
        if let Self::Done { answer } = self {
            return answer.validate();
        }
        if !fits(self, MAX_EVENT_BYTES) {
            return Err(ProtocolError::EventTooLarge);
        }
        match self {
            Self::ToolUseStart { id, name } | Self::ToolInputReady { id, name, .. } => {
                check_name(id, MAX_ID_BYTES)?;
                check_name(name, MAX_NAME_BYTES)
            }
            Self::ToolInputDelta { id, .. } => check_name(id, MAX_ID_BYTES),
            _ => Ok(()),
        }
    }
}

impl Answer {
    fn from_response(
        response: StreamResponse,
        aliases: Option<&ToolNameAliases>,
    ) -> Result<Self, ProtocolError> {
        let aliases = response.tool_name_aliases.as_ref().or(aliases);
        let answer = Self {
            content: response
                .message
                .content
                .iter()
                .map(|block| {
                    Block::try_from(block).map(|block| match block {
                        Block::ToolUse { id, name, input } => Block::ToolUse {
                            id,
                            name: canonical(aliases, name),
                            input,
                        },
                        block => block,
                    })
                })
                .collect::<Result<_, _>>()?,
            usage: response.usage,
            stop_reason: response.stop_reason,
            invalid_tool_inputs: response
                .invalid_tool_inputs
                .into_iter()
                .map(|(id, invalid)| (id, invalid.into()))
                .collect(),
        };
        answer.validate()?;
        Ok(answer)
    }

    fn validate(&self) -> Result<(), ProtocolError> {
        if !fits(self, MAX_ANSWER_BYTES) {
            return Err(ProtocolError::EventTooLarge);
        }
        for block in &self.content {
            block.check(&Role::Assistant)?;
        }
        self.invalid_tool_inputs
            .keys()
            .try_for_each(|id| check_name(id, MAX_ID_BYTES))
    }

    fn into_response(self) -> StreamResponse {
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: self.content.into_iter().map(ContentBlock::from).collect(),
                ..Message::default()
            },
            usage: self.usage,
            stop_reason: self.stop_reason,
            invalid_tool_inputs: self
                .invalid_tool_inputs
                .into_iter()
                .map(|(id, invalid)| (id, invalid.into()))
                .collect(),
            ..StreamResponse::default()
        }
    }
}

impl From<InvalidToolInput> for InvalidInput {
    fn from(invalid: InvalidToolInput) -> Self {
        Self {
            raw: invalid.raw,
            complete: invalid.complete,
            clipped: invalid.clipped,
        }
    }
}

impl From<InvalidInput> for InvalidToolInput {
    fn from(invalid: InvalidInput) -> Self {
        Self {
            raw: invalid.raw,
            complete: invalid.complete,
            clipped: invalid.clipped,
        }
    }
}

#[derive(Debug, Default)]
pub struct Encoder {
    aliases: Option<ToolNameAliases>,
}

impl Encoder {
    pub fn event(&mut self, event: ProviderEvent) -> Option<Event> {
        let event = match event {
            ProviderEvent::ToolAliases { aliases } => {
                self.aliases = aliases;
                return None;
            }
            ProviderEvent::ProviderAccountRouted { .. }
            | ProviderEvent::ProviderAccountRefused(_) => return None,
            ProviderEvent::ResponseHead => Event::ResponseHead,
            ProviderEvent::TextDelta { text } => Event::TextDelta { text },
            ProviderEvent::ThinkingDelta { text } => Event::ThinkingDelta { text },
            ProviderEvent::ThinkingProgress { estimated_tokens } => {
                Event::ThinkingProgress { estimated_tokens }
            }
            ProviderEvent::ThinkingBoundary => Event::ThinkingBoundary,
            ProviderEvent::ToolUseStart { id, name, .. } => Event::ToolUseStart {
                id,
                name: canonical(self.aliases.as_ref(), name),
            },
            ProviderEvent::ToolInputDelta { id, delta } => Event::ToolInputDelta { id, delta },
            ProviderEvent::ToolInputReady {
                id,
                name,
                input,
                invalid_input,
            } => Event::ToolInputReady {
                id,
                name: canonical(self.aliases.as_ref(), name),
                input,
                invalid: invalid_input.map(Into::into),
            },
            ProviderEvent::PromptProgress {
                processed,
                total,
                cache,
            } => Event::PromptProgress {
                processed,
                total,
                cache,
            },
        };
        event.validate().is_ok().then_some(event)
    }

    pub fn finish(self, result: Result<StreamResponse, AgentError>) -> Event {
        let failure = match result {
            Ok(response) => match Answer::from_response(response, self.aliases.as_ref()) {
                Ok(answer) => return Event::Done { answer },
                Err(error) => {
                    warn!(%error, "computer model answer refused");
                    Failure::Refused {
                        reason: Refusal::Internal,
                    }
                }
            },
            Err(error) => Failure::from(&error),
        };
        Event::Failed { failure }
    }
}

impl From<&AgentError> for Failure {
    fn from(error: &AgentError) -> Self {
        let refused = |reason| Self::Refused { reason };
        match error {
            AgentError::Cancelled => Self::Cancelled,
            AgentError::Timeout { .. } => Self::Timeout,
            AgentError::Io(_) => Self::Unreachable,
            AgentError::Http(transport) if transport.is_transient() => Self::Unreachable,
            AgentError::Refused(_) => refused(Refusal::Denied),
            AgentError::Api { .. } if error.is_context_overflow() => Self::ContextOverflow,
            AgentError::Api { .. } if error.is_model_unavailable() => Self::ModelUnavailable,
            AgentError::Api { .. } if error.is_free_usage_exhausted() => refused(Refusal::Billing),
            AgentError::Api { status, .. } => match StatusCode::from_u16(*status) {
                Ok(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) => {
                    refused(Refusal::ProviderAuth)
                }
                Ok(StatusCode::PAYMENT_REQUIRED) => refused(Refusal::Billing),
                Ok(StatusCode::TOO_MANY_REQUESTS) => Self::RateLimited,
                _ if error.is_retryable() => Self::Unavailable,
                _ => Self::Rejected,
            },
            _ => refused(Refusal::Internal),
        }
    }
}

impl From<&ProtocolError> for Failure {
    fn from(error: &ProtocolError) -> Self {
        Self::Refused {
            reason: error.refusal(),
        }
    }
}

impl From<Failure> for AgentError {
    fn from(failure: Failure) -> Self {
        let message = match failure {
            Failure::ContextOverflow => {
                return Self::api(StatusCode::PAYLOAD_TOO_LARGE.as_u16(), CONTEXT_OVERFLOW);
            }
            Failure::ModelUnavailable => {
                return Self::api(StatusCode::NOT_FOUND.as_u16(), MODEL_UNAVAILABLE);
            }
            Failure::Cancelled => return Self::Cancelled,
            Failure::Rejected => "The hub's provider rejected the request.",
            Failure::RateLimited => "The hub reached the provider's rate limit.",
            Failure::Unavailable => "The hub's provider is temporarily unavailable.",
            Failure::Unreachable => "The hub could not reach its provider.",
            Failure::Timeout => {
                "The hub timed out waiting for the model. Check usage before trying again."
            }
            Failure::Refused { reason } => reason.message(),
        };
        Self::Config {
            message: message.into(),
        }
    }
}

fn canonical(aliases: Option<&ToolNameAliases>, name: String) -> String {
    aliases
        .and_then(|aliases| aliases.get(&name))
        .cloned()
        .unwrap_or(name)
}

fn check_name(name: &str, limit: usize) -> Result<(), ProtocolError> {
    if name.is_empty()
        || name.len() > limit
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(ProtocolError::InvalidName);
    }
    Ok(())
}

fn is_level(level: &str) -> bool {
    !level.is_empty()
        && level.len() <= MAX_EFFORT_BYTES
        && level
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'))
}

fn is_base64(data: &str) -> bool {
    !data.is_empty()
        && io::copy(
            &mut DecoderReader::new(data.as_bytes(), &BASE64_STANDARD),
            &mut io::sink(),
        )
        .is_ok()
}

struct Budget(usize);

impl Write for Budget {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(buf.len())
            .ok_or(ErrorKind::FileTooLarge)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn fits(value: &impl Serialize, limit: usize) -> bool {
    serde_json::to_writer(Budget(limit), value).is_ok()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use flume::Receiver;
    use http::StatusCode;
    use serde::Serialize;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{
        ASSISTANT_ROLE, Block, Call, ComputerProvider, Encoder, Event, Failure, MAX_EVENT_BYTES,
        ProtocolError, Refusal, Request, STREAM_ENDED, Thinking, Transport,
    };
    use crate::provider::{BoxFuture, Provider};
    use crate::{
        AgentError, ContentBlock, DocumentSource, ImageMediaType, Message, Model, ProviderEvent,
        ReasoningTransport, RequestOptions, Role, StopReason, StreamResponse, TokenUsage,
        ToolNameAliases,
    };

    const MODEL_SPEC: &str = "anthropic/claude-opus-4-8";
    const OTHER_SPEC: &str = "openai/gpt-5.6-sol";
    const PURPOSE: &str = "computer";
    const SYSTEM: &str = "You run inside a computer.";
    const TOOL: &str = "shell";
    const WIRE_TOOL: &str = "Bash";
    const CALL_ID: &str = "toolu_01";
    const COMMAND: &str = "ls";
    const PROMPT: &str = "List the files.";
    const OUTPUT: &str = "Cargo.toml";
    const THOUGHT_TOKENS: u64 = 12;
    const THOUGHT: &str = "I should list them.";
    const SIGNATURE: &str = "signature";
    const PNG_DATA: &str = "iVBORw0KGgo=";
    const INPUT_TOKENS: u64 = 10;
    const OUTPUT_TOKENS: u64 = 5;
    const RETRY_AFTER_MS: u64 = 1_500;
    const ERROR_TYPE: &str = "invalid_request_error";
    const MODEL_MISSING: &str =
        r#"{"error":{"type":"not_found_error","message":"model: claude-x not found"}}"#;
    const OVERLOADED: &str = "Overloaded";
    const OVERLOADED_STATUS: u16 = 529;
    const TIMEOUT_SECS: u64 = 30;
    const SECRET: &str = "sk-secret-key";
    const PRIVATE_PATH: &str = "/home/user/.config/caudra/providers.toml";

    type Reply = fn() -> (Vec<ProviderEvent>, Result<StreamResponse, AgentError>);

    struct Hub {
        model: Model,
        reply: Reply,
        calls: Mutex<Vec<Call>>,
    }

    impl Transport for Hub {
        fn send(&self, request: Request) -> BoxFuture<'_, Result<Receiver<Event>, AgentError>> {
            Box::pin(async move {
                let (tx, rx) = flume::unbounded();
                match roundtrip(&request).into_call(&self.model, PURPOSE) {
                    Ok(call) => {
                        self.calls.lock().unwrap().push(call);
                        let (events, result) = (self.reply)();
                        let mut encoder = Encoder::default();
                        for event in events.into_iter().filter_map(|event| encoder.event(event)) {
                            tx.send(roundtrip(&event))?;
                        }
                        tx.send(roundtrip(&encoder.finish(result)))?;
                    }
                    Err(error) => tx.send(Event::Failed {
                        failure: Failure::from(&error),
                    })?,
                }
                Ok(rx)
            })
        }
    }

    struct Canned(Vec<Event>);

    impl Transport for Canned {
        fn send(&self, _request: Request) -> BoxFuture<'_, Result<Receiver<Event>, AgentError>> {
            Box::pin(async move {
                let (tx, rx) = flume::unbounded();
                for event in self.0.iter().cloned() {
                    tx.send(event)?;
                }
                Ok(rx)
            })
        }
    }

    fn roundtrip<T: Serialize + DeserializeOwned>(value: &T) -> T {
        serde_json::from_slice(&serde_json::to_vec(value).unwrap()).unwrap()
    }

    fn model() -> Model {
        Model::from_spec(MODEL_SPEC).unwrap()
    }

    fn tools() -> Value {
        json!([{
            "name": TOOL,
            "description": "Run a command",
            "input_schema": {
                "type": "object",
                "properties": {"command": {"type": "string"}},
                "required": ["command"],
            },
            "input_examples": [{"command": COMMAND}],
        }])
    }

    fn conversation() -> Vec<Message> {
        vec![
            Message::user(PROMPT.into()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::thinking(THOUGHT.into(), Some(SIGNATURE.into())),
                    ContentBlock::tool_use(CALL_ID, TOOL, json!({"command": COMMAND})),
                ],
                ..Message::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: CALL_ID.into(),
                    content: OUTPUT.into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Message::default()
            },
        ]
    }

    fn request() -> Request {
        Request::new(
            &model(),
            &conversation(),
            SYSTEM,
            &tools(),
            &RequestOptions::default(),
        )
        .unwrap()
    }

    fn stream<T: Transport>(
        provider: &ComputerProvider<T>,
        model: &Model,
    ) -> (Vec<ProviderEvent>, Result<StreamResponse, AgentError>) {
        let (tx, rx) = flume::unbounded();
        let result = smol::block_on(provider.stream_message(
            model,
            &conversation(),
            SYSTEM,
            &tools(),
            &tx,
            RequestOptions::default(),
            None,
        ));
        (rx.drain().collect(), result)
    }

    fn computer(reply: Reply) -> ComputerProvider<Hub> {
        let hub = Hub {
            model: model(),
            reply,
            calls: Mutex::default(),
        };
        ComputerProvider::new(hub, MODEL_SPEC, ReasoningTransport::AnthropicMessages)
    }

    fn canned(events: Vec<Event>) -> AgentError {
        let provider = ComputerProvider::new(Canned(events), MODEL_SPEC, ReasoningTransport::Other);
        stream(&provider, &model()).1.unwrap_err()
    }

    fn tool_call() -> (Vec<ProviderEvent>, Result<StreamResponse, AgentError>) {
        let aliases: ToolNameAliases =
            Arc::new(HashMap::from([(WIRE_TOOL.to_owned(), TOOL.to_owned())]));
        let input = json!({"command": COMMAND});
        let events = vec![
            ProviderEvent::ToolAliases {
                aliases: Some(aliases.clone()),
            },
            ProviderEvent::ResponseHead,
            ProviderEvent::ThinkingProgress {
                estimated_tokens: Some(THOUGHT_TOKENS),
            },
            ProviderEvent::ThinkingDelta {
                text: THOUGHT.into(),
            },
            ProviderEvent::ToolUseStart {
                id: CALL_ID.into(),
                name: WIRE_TOOL.into(),
                source_ordinal: Some(0),
            },
            ProviderEvent::ToolInputReady {
                id: CALL_ID.into(),
                name: WIRE_TOOL.into(),
                input: input.clone(),
                invalid_input: None,
            },
        ];
        let response = StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::thinking(THOUGHT.into(), Some(SIGNATURE.into())),
                    ContentBlock::tool_use(CALL_ID, WIRE_TOOL, input),
                ],
                ..Message::default()
            },
            usage: TokenUsage {
                input: INPUT_TOKENS,
                output: OUTPUT_TOKENS,
                ..TokenUsage::default()
            },
            stop_reason: Some(StopReason::ToolUse),
            tool_name_aliases: Some(aliases),
            ..StreamResponse::default()
        };
        (events, Ok(response))
    }

    #[test]
    fn tool_call_round_trips_through_the_hub() {
        let provider = computer(tool_call);
        let (events, result) = stream(&provider, &model());
        let response = result.unwrap();

        let calls = provider.transport.calls.lock().unwrap();
        let [call] = calls.as_slice() else {
            panic!("expected one hub call, got {}", calls.len());
        };
        assert_eq!(call.tools, tools());
        assert_eq!(call.system, SYSTEM);
        assert_eq!(call.options.purpose, Some(PURPOSE));
        assert!(call.options.cross.is_none());
        assert_eq!(
            serde_json::to_value(&call.messages).unwrap(),
            serde_json::to_value(conversation()).unwrap()
        );

        assert!(matches!(
            events.as_slice(),
            [
                ProviderEvent::ResponseHead,
                ProviderEvent::ThinkingProgress { estimated_tokens: Some(THOUGHT_TOKENS) },
                ProviderEvent::ThinkingDelta { .. },
                ProviderEvent::ToolUseStart { name: started, source_ordinal: None, .. },
                ProviderEvent::ToolInputReady { name: ready, invalid_input: None, .. },
            ] if started == TOOL && ready == TOOL
        ));
        assert_eq!(
            response.message.tool_uses().collect::<Vec<_>>(),
            [(CALL_ID, TOOL, &json!({"command": COMMAND}))]
        );
        assert!(matches!(
            &response.message.content[0],
            ContentBlock::Thinking { signature: Some(signature), .. } if signature == SIGNATURE
        ));
        assert_eq!(response.stop_reason, Some(StopReason::ToolUse));
        assert_eq!(
            (response.usage.input, response.usage.output),
            (INPUT_TOKENS, OUTPUT_TOKENS)
        );
        assert!(response.tool_name_aliases.is_none());
        assert!(response.provider_account.is_none());
    }

    #[test]
    fn guest_refuses_a_model_it_was_not_given() {
        let provider = computer(tool_call);
        let error = stream(&provider, &Model::from_spec(OTHER_SPEC).unwrap())
            .1
            .unwrap_err();
        let expected = ProtocolError::ModelMismatch {
            selected: MODEL_SPEC.into(),
        };
        assert_eq!(error.to_string(), expected.to_string());
        assert!(provider.transport.calls.lock().unwrap().is_empty());
    }

    #[test_case(json!([{"name": TOOL, "input_schema": {}, "cache_control": {"type": "ephemeral"}}]), ProtocolError::ToolShape; "unknown_tool_field")]
    #[test_case(json!([{"name": TOOL, "input_schema": []}]), ProtocolError::ToolShape; "schema_not_object")]
    #[test_case(json!([{"name": TOOL, "input_schema": {}}, {"name": TOOL, "input_schema": {}}]), ProtocolError::DuplicateTool; "duplicate_tool")]
    #[test_case(json!([{"name": "two words", "input_schema": {}}]), ProtocolError::InvalidName; "invalid_tool_name")]
    fn guest_refuses_tools_outside_the_native_shape(tools: Value, expected: ProtocolError) {
        let error = Request::new(
            &model(),
            &conversation(),
            SYSTEM,
            &tools,
            &RequestOptions::default(),
        )
        .unwrap_err();
        assert_eq!(error, expected);
    }

    #[test]
    fn guest_refuses_documents() {
        let mut messages = conversation();
        messages[0].documents.push(DocumentSource {
            url: String::new(),
            filename: None,
            page_count: 1,
            stored: None,
            data: None,
        });
        let error = Request::new(
            &model(),
            &messages,
            SYSTEM,
            &tools(),
            &RequestOptions::default(),
        )
        .unwrap_err();
        assert_eq!(error, ProtocolError::Documents);
        assert_eq!(
            Failure::from(&error),
            Failure::Refused {
                reason: Refusal::Unsupported
            }
        );
    }

    #[test]
    fn hub_refuses_misplaced_blocks() {
        let result = Block::ToolResult {
            tool_use_id: CALL_ID.into(),
            content: OUTPUT.into(),
            is_error: false,
        };
        let expected = ProtocolError::Misplaced {
            role: ASSISTANT_ROLE,
            block: result.label(),
        };
        let mut request = request();
        request.messages[1].content.push(result);
        let error = request.into_call(&model(), PURPOSE).unwrap_err();
        assert_eq!(error, expected);
        assert_eq!(
            Failure::from(&error),
            Failure::Refused {
                reason: Refusal::Invalid
            }
        );
    }

    #[test]
    fn hub_refuses_a_request_for_another_model() {
        let mut request = request();
        request.model = OTHER_SPEC.into();
        let error = request.into_call(&model(), PURPOSE).unwrap_err();
        assert_eq!(
            error,
            ProtocolError::ModelMismatch {
                selected: MODEL_SPEC.into()
            }
        );
    }

    #[test_case(Some(false), Err(ProtocolError::Vision); "model_without_vision")]
    #[test_case(Some(true), Ok(()); "model_with_vision")]
    fn hub_sends_images_only_to_models_that_read_them(
        vision: Option<bool>,
        expected: Result<(), ProtocolError>,
    ) {
        let mut request = request();
        request.messages[0].content.push(Block::Image {
            media_type: ImageMediaType::Png,
            data: PNG_DATA.into(),
        });
        let mut model = model();
        model.supports_vision_override = vision;
        assert_eq!(request.into_call(&model, PURPOSE).map(drop), expected);
    }

    #[test_case("====")]
    #[test_case("AA=A")]
    #[test_case("/missing/file")]
    fn hub_refuses_invalid_inline_images(data: &str) {
        let mut request = request();
        request.messages[0].content.push(Block::Image {
            media_type: ImageMediaType::Png,
            data: data.into(),
        });
        assert_eq!(request.validate(), Err(ProtocolError::ImageData));
    }

    #[test]
    fn hub_refuses_fields_outside_the_protocol() {
        let mut value = serde_json::to_value(request()).unwrap();
        value["max_tokens"] = json!(1);
        assert!(serde_json::from_value::<Request>(value).is_err());
    }

    #[test]
    fn hub_refuses_an_effort_that_is_not_a_level_name() {
        let mut request = request();
        request.thinking = Thinking::Effort {
            level: "High Effort".into(),
        };
        assert_eq!(
            request.into_call(&model(), PURPOSE).unwrap_err(),
            ProtocolError::Effort
        );
    }

    #[test]
    fn hub_denial_is_final() {
        let error = canned(vec![Event::Failed {
            failure: Failure::Refused {
                reason: Refusal::Denied,
            },
        }]);
        assert_eq!(error.to_string(), Refusal::Denied.message());
        assert!(!error.is_retryable());
    }

    #[test]
    fn the_guest_does_not_retry_an_interrupted_model_request() {
        let error = canned(vec![Event::ResponseHead]);
        assert!(!error.is_retryable());
        assert!(error.to_string().contains(STREAM_ENDED));
    }

    #[test]
    fn oversized_event_is_refused() {
        let error = canned(vec![Event::TextDelta {
            text: OVERLOADED.repeat(MAX_EVENT_BYTES / OVERLOADED.len() + 1),
        }]);
        assert_eq!(error.to_string(), ProtocolError::EventTooLarge.to_string());
    }

    fn rate_limited() -> AgentError {
        AgentError::Api {
            status: StatusCode::TOO_MANY_REQUESTS.as_u16(),
            message: String::new(),
            retry_after: Some(Duration::from_millis(RETRY_AFTER_MS)),
        }
    }

    fn rejected() -> AgentError {
        AgentError::api(
            StatusCode::BAD_REQUEST.as_u16(),
            json!({"error": {"type": ERROR_TYPE, "message": SECRET}}).to_string(),
        )
    }

    #[test_case(AgentError::api(StatusCode::PAYLOAD_TOO_LARGE.as_u16(), String::new()), Failure::ContextOverflow; "context_overflow")]
    #[test_case(AgentError::api(StatusCode::NOT_FOUND.as_u16(), MODEL_MISSING), Failure::ModelUnavailable; "model_unavailable")]
    #[test_case(rate_limited(), Failure::RateLimited; "rate_limited")]
    #[test_case(AgentError::api(OVERLOADED_STATUS, OVERLOADED), Failure::Unavailable; "overloaded")]
    #[test_case(rejected(), Failure::Rejected; "rejected")]
    #[test_case(AgentError::api(StatusCode::UNAUTHORIZED.as_u16(), SECRET), Failure::Refused { reason: Refusal::ProviderAuth }; "provider_auth")]
    #[test_case(AgentError::Io(io::Error::other(PRIVATE_PATH)), Failure::Unreachable; "unreachable")]
    #[test_case(AgentError::Config { message: PRIVATE_PATH.into() }, Failure::Refused { reason: Refusal::Internal }; "internal")]
    #[test_case(AgentError::Timeout { secs: TIMEOUT_SECS }, Failure::Timeout; "timeout")]
    fn provider_errors_cross_as_safe_failures(error: AgentError, expected: Failure) {
        let failure = roundtrip(&Failure::from(&error));
        assert_eq!(failure, expected);
        let guest = AgentError::from(failure);
        assert!(!guest.is_retryable());
        assert_eq!(guest.is_context_overflow(), error.is_context_overflow());
        assert_eq!(guest.is_model_unavailable(), error.is_model_unavailable());
        assert_eq!(guest.retry_after(), None);
        let shown = guest.user_message();
        assert!(
            !shown.contains(SECRET) && !shown.contains(PRIVATE_PATH),
            "{shown}"
        );
    }
}
