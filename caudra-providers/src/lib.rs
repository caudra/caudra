pub mod calibration;
mod cassette;
pub mod computer;
pub mod decision_pricing;
pub mod embedding_pricing;
pub mod embeddings;
pub mod endpoint_models;
pub mod endpoint_usage;
pub(crate) mod error;
pub mod history;
pub mod images;
pub mod manifest;
pub mod model;
pub mod model_data;
pub mod model_lookup;
pub mod model_registry;
pub mod pdf;
pub mod pricing;
pub mod provider;
pub mod provider_accounts;
pub mod provider_rename;
pub(crate) mod providers;
/// Names for auth lifecycle events, shared so the three OAuth providers report
/// the same shape under `caudra::provider`.
pub mod auth_events {
    pub const REFRESHED: &str = "auth_refreshed";
}

pub mod retry;
pub mod spending;
pub mod timing;
pub mod tokens;
pub mod transcript_pages;
pub(crate) mod types;

pub use caudra_storage::format_integer;
pub use caudra_storage::sessions::add_cost;
pub use error::{AgentError, UserFailure};
pub use history::{
    AssistantTextState, HistoryItem, HistoryItemKind, HistoryProjectionError, ItemId, MessageId,
    TranscriptPath, UserOrigin, active_history_items, active_history_refs, expand_message,
    expand_message_in, merge_history_items, project_messages, resolve_history_head,
    transcript_history_items, transcript_history_path, transcript_history_refs,
    unambiguous_transcript_history_items, validate_history_items,
};
pub use model::{
    Billing, COUNT_SUFFIXES, FastPricing, Model, ModelEntry, ModelError, ModelFacts, ModelFamily,
    ModelGeneration, ModelInfo, ModelMarker, ModelPricing, ModelPurpose, PricingTier,
    StaticReasoningOption, ThinkingSupport, TokenUsage, compact_count, format_tokens,
};
pub use pricing::{ModelSpend, NOT_BILLED_MARK, SessionSpend, model_cost, settle_session};
pub use provider::WireRequest;
pub use providers::Timeouts;
pub use providers::anthropic::auth as anthropic_auth;
pub use providers::catalog::ProviderData;
pub use providers::catalog::{
    catalog_display_name, catalog_provider, catalog_providers, model_ids, model_meta,
};
pub use providers::copilot::auth as copilot_auth;
pub use providers::copilot::decisions as copilot_decisions;
pub use providers::dynamic;
pub use providers::openai::auth as openai_auth;
pub use providers::xai::auth as xai_auth;
pub use timing::{ResponseTiming, TimedEndpoint, TimingOutcome, install_timing_sink};
pub use tokens::{
    TokenScale, estimate_tokens, estimate_tokens_cached, format_hit_rate, token_label,
};
pub use types::{
    AutopilotMessageKind, AutopilotOrigin, CacheKey, ContentBlock, DOCUMENT_OMITTED_PREFIX,
    DOCUMENT_TOKENS_PER_PAGE, DOCUMENT_UNAVAILABLE_PREFIX, DOCUMENT_UNREADABLE_PREFIX,
    DocumentSource, EFFORT_LEVELS, EMPTY_RESPONSE_MARKER, HarnessNotice, HookEventOrigin,
    IMAGE_OMITTED_NOTE, INVALID_TOOL_JSON_KEY, ImageMediaType, ImageSource, InvalidToolInput,
    MAX_TOOL_INPUT_BYTES, MIN_THINKING_BUDGET, Message, MessageKind, OutputControls,
    PDF_DATA_URL_PREFIX, PDF_MEDIA_TYPE, PEER_HOOK_SENDER, PEER_SCRIPT_SENDER, PEER_SESSION_SENDER,
    PEER_WEBHOOK_SENDER, PeerAssignment, PeerAudience, PeerCommission, PeerDeliveryIdentity,
    PeerMessageOrigin, PeerScreening, PeerScreeningKind, PeerThread, ProviderEvent, ProviderUsage,
    ReasoningOption, ReasoningOptions, ReasoningSource, ReasoningTransport, RequestOptions,
    ResolvedThinking, ResponsesReasoning, Role, StandingReminderKind, SteeringKind, SteeringOrigin,
    StopReason, StreamResponse, THINKING_USAGE, TaskEventOrigin, ThinkingConfig, ToolNameAliases,
    UsageLimit, adapt_attachments_for_model, invalid_tool_input, tag_safe_literal,
    with_inline_images,
};
