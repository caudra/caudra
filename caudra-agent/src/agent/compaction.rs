pub(super) mod retention;

use std::borrow::Cow;
use std::env;
use std::slice;
use std::sync::Arc;

use caudra_config::spaces::SpaceContext;
use caudra_config::{
    AgentConfig, CompactionBuffer, DEFAULT_COMPACTION_BUFFER,
    DEFAULT_INPUT_BUDGET_COMPACTION_BUFFER, ModelPolicy,
};
use caudra_providers::provider::Provider;
use caudra_providers::{
    CacheKey, ContentBlock, Message, MessageId, Model, ModelPurpose, ReasoningTransport,
    RequestOptions, Role, StopReason, StreamResponse, Timeouts, TokenUsage,
};
use caudra_storage::usage_ledger::LedgerPurpose;
use serde_json::Value;
use tracing::{info, warn};

pub use self::retention::Retention;
use self::retention::{RetentionPlan, rank_tool_results};
use super::budget::RequestSpend;
use super::call_ids::CallIds;
use super::history::{History, is_user_turn, repair_tool_pairs};
use super::provider_projection::collapse_stalls;
use super::requirements::{
    self, REQUIREMENTS_MARKER, REQUIREMENTS_OUTPUT_TOKENS, RequirementsInput,
};
use super::run::{
    estimate_message_tokens, last_shown_todos, restated_todos, standing_kind, stranded_reminders,
};
use super::side_model::{self, SideModel};
use super::streaming::{StreamError, StreamRetry, stream_with_retry};
use crate::cancel::CancelToken;
use crate::context::estimate_context_usage;
use crate::decisions::{DecisionFeature, NoteAnchor, NoteDraft, NoteSink};
use crate::nudge::Nudge;
use crate::restart::is_resume_nudge;
use crate::{
    AgentError, AgentEvent, BackgroundReminderContext, DoneReason, EventSender, TurnCompleteEvent,
};

/// Opens the message that follows a compaction. Stored messages are recognized
/// by it, those of older builds included, so its text never changes.
pub(super) const CONTINUE_OPENING: &str = "Continue if you have next steps, or stop and ask for clarification if you are unsure how to proceed.";
const CONTINUE_GUIDANCE: &str = "If a todo list is shown above, its latest version is current, so keep it updated with todo_write. If you learned important project context during this session, consider saving it to memory before it's lost.";
/// The turn the summary answers. It has to be in the history for the roles to
/// alternate, and the transcript already draws that seam as a border, so the
/// UI skips it by this exact text rather than drawing it twice.
pub const COMPACTION_ANCHOR: &str = "What did we do so far?";
/// What the user-facing compact command does, for every front end that offers it.
pub const COMPACT_DESCRIPTION: &str = "Summarize and compact conversation history";
const IMAGE_PLACEHOLDER: &str = "[image]";
const TOOL_RESULT_PLACEHOLDER: &str = "[tool result]";
const KEEP_LAST_TOOL_RESULTS: usize = 3;
/// Byte cap for each retained compaction tool result; truncation stays on UTF-8 boundaries.
const RETAINED_TOOL_RESULT_MAX_BYTES: usize = 2_000;
const PRESERVE_RECENT_MIN_TOKENS: u32 = 2_000;
const PRESERVE_RECENT_MAX_TOKENS: u32 = 15_000;
/// The share of the usable window the preserved tail may claim.
const PRESERVE_RECENT_FRACTION: u32 = 4;
const SUMMARY_MIN_TOKENS: u32 = 2_000;
const SUMMARY_MAX_TOKENS: u32 = 10_000;
/// The share of the usable window a summary may take.
const SUMMARY_FRACTION: u32 = 16;
/// What a word of a summary costs. Plain prose stays below it, but the paths
/// and identifiers a summary is full of come close to it.
const SUMMARY_TOKENS_PER_WORD: u32 = 2;
/// The share of a request that did not fit to drop before sending it again.
const RETRY_CUT_FRACTION: u32 = 4;
/// The window divided by this caps what the reply allowance adds to the
/// compaction reserve. An allowance past half the window is a provider
/// fallback that does not fit the model, such as a 16k output cap on an 8k
/// local model, and reserving all of it would compact after every turn.
const MAX_OUTPUT_RESERVE_DIVISOR: u32 = 2;
/// The share of the window before compaction that counts as near it.
const NEAR_OVERFLOW_DIVISOR: u32 = 10;
/// Newlines that separate the summary from the requirements section appended
/// below it, so the two never run together as one paragraph.
const BLANK_LINE_NEWLINES: usize = 2;
pub(crate) const CACHED_SUMMARY_TEXT_ONLY: &str = "Respond with text only. Do not call tools.";
const KEPT_TAIL_NOTICE: &str = "Everything from the user message that begins with the text in <kept-from> to the end of the conversation stays verbatim after your summary. Summarize only what comes before that message.";
/// Enough of the first kept message to find it, without repeating a long paste.
const KEPT_TAIL_QUOTE_MAX_BYTES: usize = 200;

// A completed request is billable even when its summary cannot replace history.
#[derive(Debug)]
pub(super) struct CompactionOutcome {
    pub spend: CompactionSpend,
    pub result: Result<(), AgentError>,
}

/// What a compaction cost, request by request, each billed as the account
/// that served it bills.
#[derive(Debug, Clone)]
pub struct CompactionSpend {
    /// The summary, at the rates of the speed it ran at.
    pub summary: RequestSpend,
    /// A cached attempt that wrote no summary before the trimmed fallback.
    pub discarded: Option<RequestSpend>,
    /// The requirements extraction, when one ran to completion, on its own
    /// model.
    pub extraction: Option<RequestSpend>,
}

impl CompactionSpend {
    /// Every request the compaction made.
    pub fn requests(&self) -> impl Iterator<Item = &RequestSpend> {
        [
            Some(&self.summary),
            self.discarded.as_ref(),
            self.extraction.as_ref(),
        ]
        .into_iter()
        .flatten()
    }

    /// The tokens summarizing took, a discarded cached attempt included.
    pub fn summary_usage(&self) -> TokenUsage {
        let mut usage = self.summary.usage;
        if let Some(discarded) = &self.discarded {
            usage += discarded.usage;
        }
        usage
    }
}

pub struct PreparedCompaction {
    pub history: History,
    pub spend: CompactionSpend,
    completed: Option<TurnCompleteEvent>,
    event_tx: EventSender,
    note: Option<NoteDraft>,
    reminders_from: usize,
    had_background: bool,
}

impl PreparedCompaction {
    pub fn validate(&self) -> Result<(), AgentError> {
        if self
            .completed
            .as_ref()
            .is_none_or(|completed| completed.message.first_text_content().is_none())
        {
            return Err(AgentError::EmptySummary);
        }
        Ok(())
    }

    pub fn refresh_reminders(&mut self, notices: Vec<Message>) {
        let mut reminders = self.history.as_slice()[self.reminders_from..].to_vec();
        for notice in notices {
            if let Some(kind) = standing_kind(&notice)
                && let Some(old) = reminders
                    .iter_mut()
                    .find(|old| standing_kind(old) == Some(kind))
            {
                *old = notice;
            } else {
                reminders.push(notice);
            }
        }
        self.history
            .replace_staged_tail(self.reminders_from, reminders);
    }

    pub fn finish(
        mut self,
        history: &mut History,
        event_tx: &EventSender,
        config: &AgentConfig,
        session: BackgroundReminderContext<'_>,
    ) -> Result<CompactionSpend, AgentError> {
        self.validate()?;
        // The live list, which may have changed while the summary was written. A fork or a
        // resumed subagent starts without one, so the last list its messages show counts.
        let todos = history
            .todos()
            .map(Cow::Borrowed)
            .or_else(|| last_shown_todos(history.as_slice()).map(Cow::Owned));
        if let Some(reminder) =
            todos.and_then(|todos| restated_todos(&todos, self.history.as_slice()))
        {
            self.history.push(reminder);
        }
        let reminders = self.history.as_slice()[self.reminders_from..].to_vec();
        let mut ids: Vec<_> = self
            .history
            .message_ids()
            .rev()
            .take(reminders.len())
            .collect();
        ids.reverse();
        history.install_compacted(std::mem::take(&mut self.history));
        event_tx.send(AgentEvent::CompactionDone {
            rewrite_generation: history.rewrite_generation(),
        })?;
        if let Some(completed) = self.completed.take() {
            event_tx.send(AgentEvent::TurnComplete(Box::new(completed)))?;
        }
        if let Some(note) = self.note.take() {
            event_tx.try_send(note.anchored(NoteAnchor::History(history.transcript().count())));
        }
        for (reminder, id) in reminders.iter().zip(ids) {
            if let Some(text) = reminder.user_text() {
                event_tx.send(AgentEvent::Injected {
                    text: text.to_owned(),
                    message_id: Some(id),
                    task_event: None,
                    peer_event: None,
                    hook_event: None,
                    autopilot_event: None,
                })?;
            }
        }
        if self.had_background || session.had_context(history) {
            session.refresh(history, event_tx, config.background_reminder_turns, true);
        }
        if let Some(hook) = session.hook {
            hook.refresh_reminder(history, event_tx, true);
        }
        Ok(self.spend.clone())
    }
}

impl Drop for PreparedCompaction {
    fn drop(&mut self) {
        if let Some(completed) = self.completed.take() {
            self.event_tx.try_send(AgentEvent::ModelUsage {
                usage: completed.usage,
                cost: completed.cost,
                billing: completed.billing,
                provider: completed.provider,
                model: completed.model,
                purpose: LedgerPurpose::Compaction,
                provider_account: completed.provider_account,
            });
        }
    }
}

fn normalize(text: &Option<String>) -> Option<&str> {
    text.as_deref().map(str::trim).filter(|t| !t.is_empty())
}

/// The Extract model, when the config asks for requirements on the summary.
/// Resolved beside the compaction model rather than inside it so both entry
/// points share one answer to "which model", and so a compaction never waits
/// on a catalog lookup it did not ask for.
pub async fn resolve_extractor(
    config: &AgentConfig,
    provider: &Arc<dyn Provider>,
    model: &Model,
    timeouts: Timeouts,
    model_policy: &ModelPolicy,
) -> Option<SideModel> {
    if !config.compaction_requirements {
        return None;
    }
    Some(
        side_model::resolve(
            ModelPurpose::Extract,
            provider,
            model,
            timeouts,
            model_policy,
            REQUIREMENTS_OUTPUT_TOKENS,
        )
        .await,
    )
}

pub(super) fn continue_message(config: &AgentConfig) -> String {
    let message = format!("{CONTINUE_OPENING} {CONTINUE_GUIDANCE}");
    match normalize(&config.post_compaction_instructions) {
        Some(extra) => format!("{message}\n\n{extra}"),
        None => message,
    }
}

pub(super) struct CompactionContext<'a> {
    pub cancel: &'a CancelToken,
    pub retry_now: &'a Nudge,
    pub config: &'a AgentConfig,
    pub space: &'a SpaceContext,
    pub extractor: Option<&'a SideModel>,
    pub retention: Option<Retention>,
    pub session: Option<BackgroundReminderContext<'a>>,
}

pub(super) async fn compact_history(
    provider: &dyn Provider,
    model: &Model,
    history: &mut History,
    event_tx: &EventSender,
    context: CompactionContext<'_>,
) -> Result<CompactionOutcome, AgentError> {
    let CompactionContext {
        cancel,
        retry_now,
        config,
        space,
        extractor,
        retention,
        session,
    } = context;
    let had_background = session
        .as_ref()
        .is_some_and(|session| session.had_context(history));
    let mut prepared = prepare_compaction(
        provider, model, model, history, event_tx, config, space, extractor, retention, None,
        cancel, retry_now,
    )
    .await?;
    prepared.had_background = had_background;
    let spend = prepared.spend.clone();
    let result = if cancel.is_cancelled() {
        Err(AgentError::Cancelled)
    } else {
        prepared
            .finish(history, event_tx, config, session.unwrap_or_default())
            .map(|_| ())
    };
    Ok(CompactionOutcome { spend, result })
}

/// The chat request a compaction on the chat's own model repeats. Sent as the
/// chat sent it, the conversation reads the prompt cache it already wrote
/// rather than writing all of it again.
pub struct CachePrefix<'a> {
    pub system: &'a str,
    pub tools: &'a Value,
    pub options: RequestOptions,
    pub cache_key: Option<&'a CacheKey>,
    /// The history as the chat request projects it.
    pub messages: &'a [Message],
}

/// Whether a compaction on `model` can read the cache a chat on `chat_model`
/// wrote: only the same model reads it, and only a model that caches prompts
/// has one to read.
pub fn reads_chat_cache(model: &Model, chat_model: &Model) -> bool {
    model.spec() == chat_model.spec() && model.pricing.cache_read > 0.0
}

/// A summary request and what came of it.
struct Summary {
    response: StreamResponse,
    fast: bool,
    note: Option<NoteDraft>,
    /// What a cached attempt that wrote no summary cost before the fallback.
    discarded: Option<RequestSpend>,
}

enum CachedSummary {
    Written(Box<StreamResponse>),
    Unusable(Option<RequestSpend>),
}

/// Has `model` summarize `history`. `chat_model` goes on with what this leaves,
/// so its window sizes both the summary and the kept tail.
#[allow(clippy::too_many_arguments)]
pub async fn prepare_compaction(
    provider: &dyn Provider,
    model: &Model,
    chat_model: &Model,
    history: &History,
    event_tx: &EventSender,
    config: &AgentConfig,
    space: &SpaceContext,
    extractor: Option<&SideModel>,
    retention: Option<Retention>,
    cache: Option<CachePrefix<'_>>,
    cancel: &CancelToken,
    retry_now: &Nudge,
) -> Result<PreparedCompaction, AgentError> {
    let compact_start = std::time::Instant::now();
    let usable = usable_window(chat_model, config.compaction_buffer);
    let head_end = head_end(history.as_slice(), preserve_recent_budget(usable));
    let summary_limit = summary_budget(usable, model);
    let cached = cache.and_then(|prefix| {
        cached_request(
            prefix,
            history.as_slice(),
            head_end,
            model,
            config,
            summary_limit,
        )
    });
    // Read before the summary runs and across every seam: the requirements
    // are what the user said, not what the last summary kept of it.
    let input = extractor.map(|_| RequirementsInput::from_items(&history.transcript_items()));

    let summarize = async {
        let discarded = match &cached {
            Some((prefix, messages)) => match summarize_from_cache(
                provider, model, prefix, messages, event_tx, cancel, retry_now,
            )
            .await?
            {
                CachedSummary::Written(response) => {
                    return Ok(Summary {
                        response: *response,
                        fast: prefix.options.clamped(model).fast,
                        note: None,
                        discarded: None,
                    });
                }
                CachedSummary::Unusable(spend) => spend,
            },
            None => None,
        };
        let mut compaction_history = collapse_stalls(repair_tool_pairs(Cow::Borrowed(
            &history.as_slice()[..head_end],
        )))
        .into_owned();
        strip_images(&mut compaction_history);
        compaction_history
            .iter_mut()
            .for_each(Message::detach_documents);
        strip_thinking(&mut compaction_history);
        let (plan, note) = match &retention {
            Some(retention) => {
                let _waiting = NoteSink::new(
                    event_tx.clone(),
                    NoteAnchor::History(history.transcript().count()),
                )
                .begin(&retention.decisions, DecisionFeature::CompactionRetention);
                rank_tool_results(&compaction_history, retention, cancel).await
            }
            None => (None, None),
        };
        strip_old_tool_results(&mut compaction_history, plan.as_ref());
        compaction_history.push(Message::user(summary_prompt(
            &compaction_history,
            config,
            summary_limit,
        )));
        let empty_tools = serde_json::json!([]);
        let max_attempts = 3;
        let mut last_error = None;
        for attempt in 0..max_attempts {
            match stream_with_retry(
                provider,
                model,
                &compaction_history,
                crate::prompt::COMPACTION_SYSTEM,
                &empty_tools,
                event_tx,
                cancel,
                retry_now,
                RequestOptions::for_purpose(LedgerPurpose::Compaction.storage_name(), space),
                None,
                None,
                CallIds::default(),
                &mut StreamRetry::default(),
                None,
                None,
            )
            .await
            {
                Ok(response) => {
                    if attempt > 0 {
                        info!(
                            attempt,
                            "compaction succeeded after truncating oldest rounds"
                        );
                    }
                    return Ok(Summary {
                        response,
                        fast: false,
                        note,
                        discarded,
                    });
                }
                Err(StreamError::Other(e))
                    if e.is_context_overflow() && attempt < max_attempts - 1 =>
                {
                    if !drop_oldest_messages(&mut compaction_history) {
                        return Err(e);
                    }
                    last_error = Some(e);
                }
                Err(e) => return Err(AgentError::from(e)),
            }
        }
        Err(last_error.unwrap())
    };
    let extract = async {
        let extractor = extractor?;
        let input = input.as_ref().filter(|input| !input.is_empty())?;
        Some(
            requirements::extract(
                &*extractor.provider,
                &extractor.model,
                space,
                input,
                None,
                cancel,
            )
            .await,
        )
    };
    let (summary, extraction) = futures_lite::future::zip(summarize, extract).await;

    let extraction = extraction.and_then(|outcome| match outcome {
        Ok(outcome) => {
            let extractor = extractor?;
            let _ = event_tx.send(
                outcome
                    .spend
                    .event(&extractor.model, LedgerPurpose::Extract),
            );
            Some((outcome.text, outcome.spend))
        }
        Err(error) => {
            warn!(%error, "requirements extraction failed; carrying the previous section forward");
            None
        }
    });
    let Summary {
        mut response,
        fast,
        note,
        discarded,
    } = summary?;
    // Signed over the summary request, which no later request repeats.
    strip_thinking(slice::from_mut(&mut response.message));
    let summary_tokens = estimate_message_tokens(slice::from_ref(&response.message));
    let (requirements, extraction) = match extraction {
        Some((text, spend)) => (text, Some(spend)),
        None => (None, None),
    };
    // A summary that failed to gain fresh requirements keeps the last ones:
    // dropping them would lose what the user said for the price of one
    // request that did not come back.
    let section = requirements.map(Cow::Owned).or_else(|| {
        input
            .as_ref()
            .and_then(RequirementsInput::prior)
            .map(Cow::Borrowed)
    });
    // Sent as a delta, not left for the message alone: the transcript every
    // surface draws is built from the stream, so an edit made after the stream
    // closed would reach storage and never the screen.
    if let Some(section) = section
        && let Some(appended) = append_requirements(&mut response.message, &section)
    {
        let _ = event_tx.send(AgentEvent::TextDelta { text: appended });
    }
    let summary = RequestSpend::of(model, &response, fast);
    let stranded = stranded_reminders(history.as_slice(), head_end);
    let unanswered = unanswered_resume(history, head_end);
    let mut staged = history.staged();
    let completed = finish_compact(
        response,
        &mut staged,
        head_end,
        compact_start,
        model,
        fast,
        summary_tokens,
        summary_limit,
    );
    match unanswered {
        Some((reminder, Some(id))) => staged.push_in(reminder, id),
        Some((reminder, None)) => staged.push(reminder),
        None => {}
    }
    let reminders_from = staged.len();
    for reminder in stranded {
        staged.push(reminder);
    }
    let prepared = PreparedCompaction {
        history: staged,
        spend: CompactionSpend {
            summary,
            discarded,
            extraction,
        },
        completed: Some(completed),
        event_tx: event_tx.clone(),
        note,
        reminders_from,
        had_background: BackgroundReminderContext::default().had_context(history),
    };
    Ok(prepared)
}

/// Appends the list under [`REQUIREMENTS_MARKER`], returning exactly the text
/// it added. The marker is added when the section is a fresh extraction and
/// already present when it is carried forward from an earlier summary.
///
/// The return value is a true continuation of what was there before, so it can
/// be sent as a stream delta: surfaces that build their transcript from deltas
/// never see a message edited after its stream closed. That is why the
/// separator counts the newlines the summary already ended with instead of
/// trimming them, which would make the new text no longer extend the old.
fn append_requirements(message: &mut Message, section: &str) -> Option<String> {
    let Some(ContentBlock::Text { text }) = message
        .content
        .iter_mut()
        .find(|block| matches!(block, ContentBlock::Text { .. }))
    else {
        return None;
    };
    let mut suffix = String::with_capacity(section.len() + REQUIREMENTS_MARKER.len() + 4);
    if !text.is_empty() {
        let present = text.len() - text.trim_end_matches('\n').len();
        for _ in present..BLANK_LINE_NEWLINES {
            suffix.push('\n');
        }
    }
    if !section.starts_with(REQUIREMENTS_MARKER) {
        suffix.push_str(REQUIREMENTS_MARKER);
        suffix.push('\n');
    }
    suffix.push_str(section.trim());
    suffix.push('\n');
    text.push_str(&suffix);
    Some(suffix)
}

fn limit_prompt(limit: u32) -> String {
    crate::prompt::COMPACTION_LIMIT
        .replace(crate::prompt::TOKENS_SLOT, &limit.to_string())
        .replace(
            crate::prompt::WORDS_SLOT,
            &(limit / SUMMARY_TOKENS_PER_WORD).to_string(),
        )
}

fn summary_prompt(head: &[Message], config: &AgentConfig, limit: u32) -> String {
    let mut prompt = [crate::prompt::COMPACTION_USER, &limit_prompt(limit)].join("\n\n");
    if head.iter().any(|message| message.is_compaction_summary) {
        prompt.push_str("\n\n");
        prompt.push_str(crate::prompt::COMPACTION_MERGE);
    }
    if let Some(extra) = normalize(&config.compaction_instructions) {
        prompt.push_str("\n\nAdditional instructions:\n");
        prompt.push_str(extra);
    }
    prompt
}

/// The cached request, or `None` when it cannot go out: the tail has no text
/// to name where the summary stops, or the conversation with the instruction
/// and the reply's allowance would not fit the window.
fn cached_request<'a>(
    prefix: CachePrefix<'a>,
    history: &[Message],
    head_end: usize,
    model: &Model,
    config: &AgentConfig,
    limit: u32,
) -> Option<(CachePrefix<'a>, Vec<Message>)> {
    let instruction = Message::user(cached_summary_prompt(history, head_end, config, limit)?);
    let estimated = estimate_context_usage(model, prefix.system, prefix.tools, prefix.messages)
        .used()
        .saturating_add(estimate_message_tokens(slice::from_ref(&instruction)));
    let ceiling = model.context_window.saturating_sub(output_allowance(model));
    if estimated >= ceiling {
        info!(
            estimated,
            ceiling, "cached compaction request does not fit; sending a trimmed copy"
        );
        return None;
    }
    let mut messages = Vec::with_capacity(prefix.messages.len() + 1);
    messages.extend_from_slice(prefix.messages);
    messages.push(instruction);
    Some((prefix, messages))
}

/// The instruction appended to the conversation as the chat sent it. It
/// carries what the trimmed request puts in its system prompt, and names the
/// message the kept tail starts at by quoting it, since the model sees no
/// indices. `None` when that message has no text to quote.
fn cached_summary_prompt(
    history: &[Message],
    head_end: usize,
    config: &AgentConfig,
    limit: u32,
) -> Option<String> {
    let mut prompt = format!(
        "{}\n\n{CACHED_SUMMARY_TEXT_ONLY}\n\n{}",
        crate::prompt::COMPACTION_SYSTEM.trim_end(),
        summary_prompt(&history[..head_end], config, limit),
    );
    let Some(kept) = history.get(head_end) else {
        return Some(prompt);
    };
    let text = kept.first_text_content()?.trim();
    let quote = &text[..utf8_prefix_end(text, KEPT_TAIL_QUOTE_MAX_BYTES)];
    let begins_alike = |message: &&Message| {
        is_user_turn(message)
            && message
                .first_text_content()
                .is_some_and(|text| text.trim().starts_with(quote))
    };
    let repeats = history[head_end..].iter().filter(begins_alike).count();
    prompt.push_str("\n\n");
    prompt.push_str(KEPT_TAIL_NOTICE);
    if history[..head_end]
        .iter()
        .any(|message| begins_alike(&message))
        || repeats > 1
    {
        prompt.push(' ');
        prompt.push_str(&repeated_quote_notice(repeats));
    }
    prompt.push_str(&format!("\n<kept-from>\n{quote}\n</kept-from>"));
    Some(prompt)
}

fn repeated_quote_notice(repeats: usize) -> String {
    format!(
        "Several user messages begin this way. Counting back from the end of the conversation, it is number {repeats} of them."
    )
}

/// Asks for the summary on the conversation as the chat sent it. A reply
/// that calls a tool or holds no text is no summary, and a request the
/// window refuses never produced one, so both leave it to the trimmed copy.
async fn summarize_from_cache(
    provider: &dyn Provider,
    model: &Model,
    prefix: &CachePrefix<'_>,
    messages: &[Message],
    event_tx: &EventSender,
    cancel: &CancelToken,
    retry_now: &Nudge,
) -> Result<CachedSummary, AgentError> {
    let result = stream_with_retry(
        provider,
        model,
        messages,
        prefix.system,
        prefix.tools,
        event_tx,
        cancel,
        retry_now,
        prefix.options.clone(),
        prefix.cache_key,
        None,
        CallIds::default(),
        &mut StreamRetry::default(),
        None,
        None,
    )
    .await;
    let response = match result {
        Ok(response) => response,
        Err(StreamError::Other(error)) if error.is_context_overflow() => {
            warn!(%error, "cached compaction request overflowed; sending a trimmed copy");
            return Ok(CachedSummary::Unusable(None));
        }
        Err(error) => return Err(error.into()),
    };
    let streamed =
        !response.message.content.is_empty() || response.stop_reason == Some(StopReason::Refusal);
    if !response.message.has_tool_calls() && response.message.first_text_content().is_some() {
        return Ok(CachedSummary::Written(Box::new(response)));
    }
    warn!(
        called_tools = response.message.has_tool_calls(),
        "cached compaction reply held no summary; sending a trimmed copy"
    );
    let spend = RequestSpend::of(model, &response, prefix.options.clamped(model).fast);
    let _ = event_tx.send(spend.event(model, LedgerPurpose::Compaction));
    if streamed {
        event_tx.send(AgentEvent::StreamReset)?;
    }
    Ok(CachedSummary::Unusable(Some(spend)))
}

/// How many trailing tokens survive compaction verbatim. Summarizing the whole
/// session throws away the turns most likely to matter next, so the newest ones
/// are kept as they are and only what precedes them is summarized.
fn preserve_recent_budget(usable: u32) -> u32 {
    (usable / PRESERVE_RECENT_FRACTION)
        .clamp(PRESERVE_RECENT_MIN_TOKENS, PRESERVE_RECENT_MAX_TOKENS)
}

/// The most tokens a summary may take. Every later request carries it, and the
/// next summary builds on it, so without a maximum it grows with each
/// compaction. Never more than `writer` can put out.
fn summary_budget(usable: u32, writer: &Model) -> u32 {
    let share = (usable / SUMMARY_FRACTION).clamp(SUMMARY_MIN_TOKENS, SUMMARY_MAX_TOKENS);
    writer
        .max_output_tokens
        .map_or(share, |allowance| share.min(allowance))
}

/// Index where the preserved tail begins. A cut is only legal at a genuine user
/// turn: anywhere else severs a tool result from its call and leaves a history
/// the provider rejects and the session refuses to checkpoint. Returns
/// `messages.len()` when no legal cut fits the budget, which summarizes
/// everything rather than handing the summarizer an empty head.
fn head_end(messages: &[Message], budget: u32) -> usize {
    let mut tokens = 0;
    let mut split = messages.len();
    for (index, message) in messages.iter().enumerate().rev() {
        tokens += estimate_message_tokens(slice::from_ref(message));
        if tokens > budget {
            break;
        }
        if index > 0 && is_user_turn(message) {
            split = index;
        }
    }
    split
}

/// The latest restart reminder the model has not answered yet, when the cut at `head_end`
/// summarizes it, with the message it is kept under where the history names one, so every
/// surface that showed it keeps one row. A run picked up with no prompt of its own has only it
/// to go on, and the cut otherwise leaves it to the summary to tell.
fn unanswered_resume(history: &History, head_end: usize) -> Option<(Message, Option<MessageId>)> {
    let messages = history.as_slice();
    let answered = messages
        .iter()
        .rposition(|message| message.role == Role::Assistant)
        .map_or(0, |at| at + 1);
    let at = (answered..messages.len()).rev().find(|&at| {
        !is_user_turn(&messages[at]) && messages[at].user_text().is_some_and(is_resume_nudge)
    })?;
    if at >= head_end {
        return None;
    }
    let ids: Vec<_> = history.message_ids().collect();
    let id = (ids.len() == messages.len()).then(|| ids[at]);
    Some((messages[at].clone(), id))
}

#[allow(clippy::too_many_arguments)]
fn finish_compact(
    mut response: StreamResponse,
    history: &mut History,
    head_end: usize,
    compact_start: std::time::Instant,
    model: &Model,
    fast: bool,
    summary_tokens: u32,
    summary_limit: u32,
) -> TurnCompleteEvent {
    // Set before the clone below: the event is how every surface learns the
    // turn was a summary, and one that denies it gets drawn as an ordinary
    // reply.
    response.message.is_compaction_summary = true;
    let completed = TurnCompleteEvent {
        message: response.message.clone(),
        usage: response.usage,
        model: model.id.clone(),
        provider: model.provider.to_string(),
        purpose: LedgerPurpose::Compaction,
        interrupted: false,
        cost: model.billed_cost(&response.usage, fast),
        billing: response.billing(model),
        provider_account: response.provider_account_name(),
        context_size: Some(u32::try_from(response.usage.output).unwrap_or(u32::MAX)),
        context_window: model.context_window,
    };

    // Swapping the history for a summary the model never wrote would throw the
    // session away for nothing.
    if response.message.first_text_content().is_none() {
        return completed;
    }

    let summarized = &history.as_slice()[..head_end];
    response.message.retained_output_refs = retained_output_refs(summarized);
    response.message.retained_subagent_ids = retained_subagent_ids(summarized);

    let mut tail = history.as_slice()[head_end..].to_vec();
    strip_invalidated_thinking(&mut tail);
    let preserved = tail.len();
    // Read before the swap, and taken at the boundary rather than at the head:
    // the preserved tail is re-expanded with fresh ids below the summary, so
    // pointing at the head would draw those turns on both sides of the seam.
    let superseded = history.item_at_message_boundary(head_end);
    let mut new_history = Vec::with_capacity(preserved + 2);
    new_history.push(Message::synthetic(COMPACTION_ANCHOR.into()));
    new_history.push(response.message);
    new_history.extend(tail);
    history.replace_superseding(
        repair_tool_pairs(Cow::Owned(new_history)).into_owned(),
        superseded,
    );
    info!(
        model = %model.id,
        duration_ms = compact_start.elapsed().as_millis() as u64,
        summarized = head_end,
        preserved,
        summary_tokens,
        summary_limit,
        "compaction completed"
    );

    completed
}

fn retained_output_refs(messages: &[Message]) -> Vec<caudra_storage::tool_outputs::ToolOutputRef> {
    let mut retained_ids = std::collections::HashSet::new();
    messages
        .iter()
        .flat_map(|message| {
            message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::ToolResult {
                        output_ref: Some(output_ref),
                        ..
                    } => Some(output_ref),
                    _ => None,
                })
                .chain(message.retained_output_refs.iter())
        })
        .filter(|output_ref| retained_ids.insert(&output_ref.id))
        .cloned()
        .collect()
}

fn retained_subagent_ids(messages: &[Message]) -> Vec<String> {
    let mut retained = std::collections::HashSet::new();
    for message in messages {
        retained.extend(message.retained_subagent_ids.iter().cloned());
        for block in &message.content {
            if let ContentBlock::ToolUse { id, .. } = block {
                retained.insert(id.clone());
            }
        }
    }
    let mut retained: Vec<_> = retained.into_iter().collect();
    retained.sort();
    retained
}

pub async fn compact(
    provider: &dyn Provider,
    model: &Model,
    history: &mut History,
    event_tx: &EventSender,
    config: &AgentConfig,
    extractor: Option<&SideModel>,
) -> Result<CompactionSpend, AgentError> {
    compact_with_session(
        provider,
        model,
        history,
        event_tx,
        config,
        extractor,
        BackgroundReminderContext::default(),
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn compact_with_session(
    provider: &dyn Provider,
    model: &Model,
    history: &mut History,
    event_tx: &EventSender,
    config: &AgentConfig,
    extractor: Option<&SideModel>,
    session: BackgroundReminderContext<'_>,
    retention: Option<Retention>,
) -> Result<CompactionSpend, AgentError> {
    event_tx.send(AgentEvent::Compacting)?;
    let cancel = CancelToken::none();
    let compacted = compact_history(
        provider,
        model,
        history,
        event_tx,
        CompactionContext {
            space: &SpaceContext::detached(),
            cancel: &cancel,
            retry_now: &Nudge::default(),
            config,
            extractor,
            retention,
            session: Some(session),
        },
    )
    .await?;
    compacted.result?;
    append_post_compaction_instructions(history, event_tx, config)?;

    event_tx.send(AgentEvent::Done {
        usage: compacted.spend.summary_usage(),
        num_turns: 1,
        reason: DoneReason::EndTurn,
    })?;

    Ok(compacted.spend)
}

pub fn append_post_compaction_instructions(
    history: &mut History,
    event_tx: &EventSender,
    config: &AgentConfig,
) -> Result<(), AgentError> {
    if let Some(post) = normalize(&config.post_compaction_instructions) {
        history.push(Message::synthetic(post.to_owned()));
        event_tx.send(AgentEvent::Injected {
            text: post.to_owned(),
            message_id: history.message_ids().next_back(),
            task_event: None,
            peer_event: None,
            hook_event: None,
            autopilot_event: None,
        })?;
    }
    Ok(())
}

/// A window that excludes output only needs the reserve to absorb estimation
/// drift, so it holds back less than one that has to fit a response as well.
/// On a window the reply shares, the reserve never drops below the reply's
/// allowance: a prompt that leaves no room for it is refused, by the provider
/// or by the request preflight, so compaction has to fire before that point.
pub(crate) fn compaction_reserve(model: &Model, configured: Option<CompactionBuffer>) -> u32 {
    let reply_room = output_allowance(model).min(model.context_window / MAX_OUTPUT_RESERVE_DIVISOR);
    configured
        .unwrap_or(if model.window_excludes_output {
            DEFAULT_INPUT_BUDGET_COMPACTION_BUFFER
        } else {
            DEFAULT_COMPACTION_BUFFER
        })
        .resolve(model.context_window)
        .max(reply_room)
}

/// The part of the window a reply may claim, which a prompt cannot use.
pub(crate) fn output_allowance(model: &Model) -> u32 {
    if model.window_excludes_output {
        0
    } else {
        model.max_output_tokens.unwrap_or_default()
    }
}

/// How far a conversation may fill the window before it is compacted.
fn usable_window(model: &Model, buffer: Option<CompactionBuffer>) -> u32 {
    model
        .context_window
        .saturating_sub(compaction_reserve(model, buffer))
}

pub(super) fn is_overflow(
    usage: &TokenUsage,
    model: &Model,
    buffer: Option<CompactionBuffer>,
) -> bool {
    usage.context_tokens() >= u64::from(usable_window(model, buffer))
}

/// Whether `usage` is within a [`NEAR_OVERFLOW_DIVISOR`]th of the window of
/// compacting, while the model still has requests left to act in.
pub(super) fn nears_overflow(
    usage: &TokenUsage,
    model: &Model,
    buffer: Option<CompactionBuffer>,
) -> bool {
    let near =
        usable_window(model, buffer).saturating_sub(model.context_window / NEAR_OVERFLOW_DIVISOR);
    usage.context_tokens() >= u64::from(near)
}

fn strip_images(messages: &mut [Message]) {
    for msg in messages {
        for block in &mut msg.content {
            if matches!(block, ContentBlock::Image { .. }) {
                *block = ContentBlock::Text {
                    text: IMAGE_PLACEHOLDER.into(),
                };
            }
        }
    }
}

fn strip_thinking(messages: &mut [Message]) {
    for msg in messages {
        msg.content.retain(|block| !block.is_thinking());
    }
}

/// Anthropic signs each thinking block over everything before it, and the
/// summary replaces that prefix, so no kept block would pass the check again.
/// Removing every one is valid on any provider. Only Anthropic reasoning is
/// touched, so OpenAI reasoning items and Gemini signatures survive. A reply
/// that was only thinking goes too; padding stays, since it marks a turn that
/// said nothing.
fn strip_invalidated_thinking(tail: &mut Vec<Message>) {
    tail.retain_mut(|message| {
        let signed = message
            .reasoning_source
            .as_ref()
            .is_some_and(|source| source.transport == ReasoningTransport::AnthropicMessages);
        if !signed || !message.content.iter().any(ContentBlock::is_thinking) {
            return true;
        }
        strip_thinking(slice::from_mut(message));
        message.is_empty_padding() || !message.content.is_empty()
    });
}

fn strip_old_tool_results(messages: &mut [Message], plan: Option<&RetentionPlan>) {
    let mut seen = 0;
    for message in messages.iter_mut().rev() {
        for block in message.content.iter_mut().rev() {
            if let ContentBlock::ToolResult {
                content,
                output_ref,
                ..
            } = block
            {
                if let Some(excerpt) = plan.and_then(|plan| plan.excerpt(seen)) {
                    excerpt.clone_into(content);
                } else if plan.map_or(seen < KEEP_LAST_TOOL_RESULTS, |plan| plan.keeps(seen)) {
                    bound_retained_tool_result(content, output_ref.as_ref());
                } else {
                    *content = output_ref.as_ref().map_or_else(
                        || TOOL_RESULT_PLACEHOLDER.into(),
                        |output_ref| format!("[tool result omitted; output ID: {}]", output_ref.id),
                    );
                }
                seen += 1;
            }
        }
    }
}

fn bound_retained_tool_result(
    content: &mut String,
    output_ref: Option<&caudra_storage::tool_outputs::ToolOutputRef>,
) {
    if content.len() <= RETAINED_TOOL_RESULT_MAX_BYTES {
        return;
    }

    let marker = output_ref.map_or_else(
        || "[tool result truncated for compaction; middle omitted]".into(),
        |output_ref| {
            format!(
                "[tool result truncated for compaction; middle omitted; full output ID: {id}. Retain this ID in the resulting summary.]",
                id = output_ref.id,
            )
        },
    );
    let separator = "\n\n";
    let retained_budget = RETAINED_TOOL_RESULT_MAX_BYTES
        .saturating_sub(separator.len() * 2)
        .saturating_sub(marker.len());
    let head_end = utf8_prefix_end(content, retained_budget.div_ceil(2));
    let tail_start = utf8_suffix_start(content, retained_budget / 2);
    *content = format!(
        "{}{}{}{}{}",
        &content[..head_end],
        separator,
        marker,
        separator,
        &content[tail_start..]
    );
}

fn utf8_prefix_end(text: &str, max_bytes: usize) -> usize {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

fn utf8_suffix_start(text: &str, max_bytes: usize) -> usize {
    let mut start = text.len().saturating_sub(max_bytes);
    while !text.is_char_boundary(start) {
        start += 1;
    }
    start
}

/// Drops the oldest messages of a request that did not fit until a quarter of its tokens is
/// gone, and returns whether any went. An earlier summary stays, since nothing else tells what
/// it covers, and so does the last message before the instructions. A user message has to
/// follow that summary or open the request, so one that does goes only after its replies.
/// Where a reply opens the request instead, that goes first.
fn drop_oldest_messages(messages: &mut Vec<Message>) -> bool {
    let first = messages
        .iter()
        .position(|message| message.is_compaction_summary)
        .map_or(0, |summary| summary + 1);
    let sent = messages.len();
    let mut wanted = estimate_message_tokens(messages) / RETRY_CUT_FRACTION;
    while wanted > 0 && messages.len() > first + 2 {
        let has_replies = messages[first].role == Role::User && !is_user_turn(&messages[first + 1]);
        let oldest = first + usize::from(has_replies);
        // Results go with the call they answer.
        let end = oldest + 1 + usize::from(messages[oldest].has_tool_calls());
        if end + 2 > messages.len() {
            break;
        }
        wanted = wanted.saturating_sub(estimate_message_tokens(&messages[oldest..end]));
        messages.drain(oldest..end);
    }
    messages.len() < sent
}

pub fn auto_compact_enabled() -> bool {
    env::var("CAUDRA_DISABLE_AUTOCOMPACT")
        .map(|v| v != "1" && v != "true")
        .unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use caudra_providers::provider::{BoxFuture, Provider};
    use caudra_providers::{
        Billing, CacheKey, ContentBlock, HarnessNotice, ImageMediaType, ImageSource, Message,
        Model, ModelPricing, ProviderEvent, ReasoningSource, RequestOptions, Role, StopReason,
        StreamResponse, TokenUsage,
    };
    use caudra_storage::StateDir;
    use caudra_storage::id::{SessionId, SessionRef};
    use caudra_storage::tool_outputs::ToolOutputRef;
    use serde_json::Value;
    use tempfile::TempDir;
    use test_case::test_case;

    use super::*;
    use crate::agent::history::{is_refusal_marker, refusal_marker, remove_orphaned_tool_results};
    use crate::mcp::code::catalog::Helpers;
    use crate::session_fork::{ForkTarget, fork_stored_session};
    use crate::tools::TODOWRITE_TOOL_NAME;
    use crate::tools::native::todo_write;
    use crate::tools::test_support::{SERVING_ACCOUNT, api_key_account, subscription_account};
    use crate::types::{TodoItem, TodoPriority, TodoStatus};
    use crate::{AgentConfig, AgentMode, StoredSession, ToolDoneEvent, ToolOutput};

    const KEPT_THINKING: &str = "weighing the kept turn";
    const NOTICE_KEPT_TYPED: &str = "the plan notice stays a harness notice across compaction";
    const KEPT_SIGNATURE: &str = "signed-over-the-old-prefix";
    const KEPT_REPLY: &str = "reply two";
    /// The anchor, the summary and the kept user turn come first.
    const KEPT_REPLY_INDEX: usize = 3;
    const ACTIVE_PLAN: &str = "current-plan";
    const PREVIOUS_PLAN: &str = "previous-plan";
    const OLD_ENVIRONMENT: &str = "<system-reminder>\n# Environment\n\n- Working directory: /old\n- Date: 2026-10-16\n</system-reminder>";
    const FRESH_ENVIRONMENT: &str = "<system-reminder>\n# Environment\n\n- Working directory: /new\n- Date: 2026-10-26\n</system-reminder>";
    const KEPT_PROMPT: &str = "keep this turn";
    const CACHING_MODEL_SPEC: &str = "anthropic/claude-sonnet-4-5";
    const OTHER_MODEL_SPEC: &str = "anthropic/claude-opus-4-1";
    const CACHE_READ_RATE: f64 = 0.3;
    const IMAGE_DATA: &str = "aGVsbG8=";

    pub(super) struct MockProvider {
        responses: Mutex<Vec<Result<StreamResponse, AgentError>>>,
        requests: Mutex<Vec<Vec<Message>>>,
    }

    impl MockProvider {
        pub(super) fn new(responses: Vec<Result<StreamResponse, AgentError>>) -> Self {
            Self {
                responses: Mutex::new(responses),
                requests: Mutex::new(Vec::new()),
            }
        }
    }

    impl Provider for MockProvider {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            messages: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async {
                self.requests.lock().unwrap().push(messages.to_vec());
                let mut responses = self.responses.lock().unwrap();
                assert!(!responses.is_empty(), "MockProvider: no more responses");
                responses.remove(0)
            })
        }

        fn list_models(
            &self,
        ) -> BoxFuture<'_, Result<Vec<caudra_providers::ModelInfo>, AgentError>> {
            Box::pin(async { unreachable!() })
        }
    }

    pub(super) fn default_model() -> Model {
        Model::from_spec("anthropic/claude-sonnet-4-20250514").unwrap()
    }

    const SMALL_REPLY_ALLOWANCE: u32 = 8_192;

    /// The reply allowance stays below the percentage reserves the overflow
    /// cases expect, so they measure the percentage alone.
    fn small_context_model(context_window: u32) -> Model {
        let mut model = default_model();
        model.context_window = context_window;
        model.max_output_tokens = Some(SMALL_REPLY_ALLOWANCE);
        model
    }

    fn sized_model(context_window: u32, max_output_tokens: u32) -> Model {
        let mut model = small_context_model(context_window);
        model.max_output_tokens = Some(max_output_tokens);
        model
    }

    fn input_budget_model(context_window: u32) -> Model {
        let mut model = small_context_model(context_window);
        model.window_excludes_output = true;
        model
    }

    fn assistant_text(text: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
            ..Default::default()
        }
    }

    fn reasoned_reply(transport: ReasoningTransport, reply: Option<&str>) -> Message {
        let mut content = vec![ContentBlock::thinking(
            KEPT_THINKING.into(),
            Some(KEPT_SIGNATURE.into()),
        )];
        content.extend(reply.map(|text| ContentBlock::Text { text: text.into() }));
        Message {
            role: Role::Assistant,
            content,
            reasoning_source: Some(ReasoningSource::new(&default_model(), transport)),
            ..Default::default()
        }
    }

    fn tool_result_carrier(id: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![tool_result(id)],
            ..Default::default()
        }
    }

    pub(super) fn text_response(stop_reason: StopReason) -> StreamResponse {
        StreamResponse {
            message: assistant_text("response"),
            usage: TokenUsage::default(),
            stop_reason: Some(stop_reason),
            ..Default::default()
        }
    }

    async fn prepare(
        provider: &MockProvider,
        writer: &Model,
        chat_model: &Model,
        history: &History,
        cache: Option<CachePrefix<'_>>,
        events: &EventSender,
    ) -> PreparedCompaction {
        prepare_compaction(
            provider,
            writer,
            chat_model,
            history,
            events,
            &AgentConfig::default(),
            &SpaceContext::detached(),
            None,
            None,
            cache,
            &CancelToken::none(),
            &Nudge::default(),
        )
        .await
        .unwrap()
    }

    #[test]
    fn compact_replaces_history_with_summary() {
        smol::block_on(async {
            let provider: std::sync::Arc<dyn Provider> = std::sync::Arc::new(MockProvider::new(
                vec![Ok(text_response(StopReason::EndTurn))],
            ));
            let model = default_model();
            let (raw_tx, _rx) = flume::unbounded();
            let mut history = History::new(vec![
                Message::user("first".into()),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: "reply".into(),
                    }],
                    ..Default::default()
                },
            ]);

            compact(
                &*provider,
                &model,
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let msgs = history.as_slice();
            assert_eq!(msgs.len(), 2);
            assert!(matches!(msgs[0].role, Role::User));
            assert!(matches!(msgs[1].role, Role::Assistant));
        });
    }

    /// `/compact` reaches `compact` directly rather than through the auto path,
    /// and the UI draws the compaction border from this event.
    #[test]
    fn compact_announces_itself_before_summarizing() {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, rx) = flume::unbounded();
            let mut history = History::new(vec![Message::user("work".into())]);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            assert!(matches!(rx.recv().unwrap().event, AgentEvent::Compacting));
        });
    }

    const SUMMARY_TEXT: &str = "response";
    const SERVING_PROVIDER: &str = "anthropic";
    const EXTRACTED: &str = "## Requirements\n- build /extract";
    const PREVIOUS_SECTION: &str = "# User requirements\n## Requirements\n- keep me";

    fn extractor(responses: Vec<Result<StreamResponse, AgentError>>) -> SideModel {
        SideModel {
            provider: Arc::new(MockProvider::new(responses)),
            model: default_model(),
        }
    }

    fn text_of(response: &str) -> StreamResponse {
        StreamResponse {
            message: assistant_text(response),
            usage: TokenUsage {
                input: 3,
                ..Default::default()
            },
            stop_reason: Some(StopReason::EndTurn),
            ..Default::default()
        }
    }

    fn summary_text(history: &History) -> &str {
        history.as_slice()[1].first_text_content().unwrap()
    }

    /// The list rides the summary under its own marker, and the extractor is
    /// handed what the user said rather than the transcript the summarizer
    /// gets.
    #[test]
    fn compact_appends_the_extracted_requirements() {
        smol::block_on(async {
            let summary = StreamResponse {
                provider_account: Some(subscription_account(SERVING_PROVIDER)),
                ..text_response(StopReason::EndTurn)
            };
            let provider = MockProvider::new(vec![Ok(summary)]);
            let extraction = StreamResponse {
                provider_account: Some(api_key_account(SERVING_PROVIDER)),
                ..text_of(EXTRACTED)
            };
            let extractor = extractor(vec![Ok(extraction)]);
            let (raw_tx, rx) = flume::unbounded();
            let mut history = History::new(vec![Message::user("work".into())]);

            let spend = compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                Some(&extractor),
            )
            .await
            .unwrap();

            assert_eq!(
                summary_text(&history),
                format!("{SUMMARY_TEXT}\n\n{REQUIREMENTS_MARKER}\n{EXTRACTED}\n")
            );
            assert_eq!(spend.summary.billing, Billing::Subscription);
            assert_eq!(spend.extraction.map(|spend| spend.usage.input), Some(3));
            let extracted: Vec<(Billing, Option<String>)> = rx
                .drain()
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::ModelUsage {
                        purpose: LedgerPurpose::Extract,
                        billing,
                        provider_account,
                        ..
                    } => Some((billing, provider_account)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                extracted,
                vec![(Billing::Api, Some(SERVING_ACCOUNT.to_owned()))]
            );
            let requests = provider.requests.lock().unwrap();
            assert!(
                !requests[0]
                    .iter()
                    .any(|message| message.user_text().is_some_and(|t| t.contains("[user 1]")))
            );
        });
    }

    /// The section is appended after the summary's stream has closed, so it is
    /// streamed too. A surface that builds its transcript from the stream would
    /// otherwise draw a summary its own session file contradicts. The delta has
    /// to be a true continuation of the streamed text, which is why the blank
    /// line counts what the summary already ended with.
    #[test_case(SUMMARY_TEXT, "\n\n" ; "no_trailing_newline")]
    #[test_case("response\n", "\n" ; "one_trailing_newline")]
    #[test_case("response\n\n", "" ; "already_a_blank_line")]
    fn the_appended_section_is_streamed_as_a_delta(summary: &str, separator: &str) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_of(summary))]);
            let extractor = extractor(vec![Ok(text_of(EXTRACTED))]);
            let (raw_tx, rx) = flume::unbounded();
            let mut history = History::new(vec![Message::user("work".into())]);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                Some(&extractor),
            )
            .await
            .unwrap();

            let delta = rx
                .drain()
                .find_map(|envelope| match envelope.event {
                    AgentEvent::TextDelta { text } => Some(text),
                    _ => None,
                })
                .expect("the append is streamed");
            assert_eq!(
                delta,
                format!("{separator}{REQUIREMENTS_MARKER}\n{EXTRACTED}\n")
            );
            assert_eq!(format!("{summary}{delta}"), summary_text(&history));
        });
    }

    /// The event is how every surface learns the turn was a summary, so the
    /// flag has to be set before the message is cloned into it.
    #[test]
    fn the_turn_complete_event_marks_the_summary() {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, rx) = flume::unbounded();
            let mut history = History::new(vec![Message::user("work".into())]);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let turn = rx
                .drain()
                .find_map(|envelope| match envelope.event {
                    AgentEvent::TurnComplete(turn) => Some(turn),
                    _ => None,
                })
                .expect("the summary completes a turn");
            assert!(matches!(turn.purpose, LedgerPurpose::Compaction));
            assert!(turn.message.is_compaction_summary);
        });
    }

    #[test_case(Err(AgentError::EmptySummary) ; "request_failed")]
    #[test_case(Ok(text_of("  ")) ; "nothing_usable")]
    fn a_failed_extraction_carries_the_previous_section_forward(
        outcome: Result<StreamResponse, AgentError>,
    ) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let extractor = extractor(vec![outcome]);
            let (raw_tx, _rx) = flume::unbounded();
            let mut previous = assistant_text(&format!("old summary\n\n{PREVIOUS_SECTION}\n"));
            previous.is_compaction_summary = true;
            let mut history = History::new(vec![
                Message::synthetic(COMPACTION_ANCHOR.into()),
                previous,
                Message::user("more work".into()),
            ]);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                Some(&extractor),
            )
            .await
            .unwrap();

            assert_eq!(
                summary_text(&history),
                format!("{SUMMARY_TEXT}\n\n{PREVIOUS_SECTION}\n")
            );
        });
    }

    #[test]
    fn no_extractor_leaves_the_summary_alone() {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, _rx) = flume::unbounded();
            let mut history = History::new(vec![Message::user("work".into())]);

            let spend = compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            assert_eq!(summary_text(&history), SUMMARY_TEXT);
            assert!(spend.extraction.is_none());
        });
    }

    #[test]
    fn the_merge_prompt_tells_the_summarizer_to_omit_the_section() {
        assert!(crate::prompt::COMPACTION_MERGE.contains(REQUIREMENTS_MARKER));
    }

    #[test]
    fn compact_preserves_recent_turns_verbatim() {
        smol::block_on(async {
            const OLD: &str = "first";
            const RECENT: &str = "second";
            const RECENT_REPLY: &str = "reply two";

            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, _rx) = flume::unbounded();
            let mut history = History::new(vec![
                Message::user(OLD.into()),
                assistant_text("reply one"),
                Message::user(RECENT.into()),
                assistant_text(RECENT_REPLY),
            ]);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let msgs = history.as_slice();
            assert_eq!(msgs.len(), 4);
            assert!(msgs[1].is_compaction_summary);
            assert_eq!(msgs[2].user_text(), Some(RECENT));
            assert_eq!(msgs[3].first_text_content(), Some(RECENT_REPLY));

            let summarized = provider.requests.lock().unwrap()[0].clone();
            let reached_summarizer = |text| summarized.iter().any(|m| m.user_text() == Some(text));
            assert!(reached_summarizer(OLD), "the head must be summarized");
            assert!(
                !reached_summarizer(RECENT),
                "the preserved tail must not be summarized as well"
            );
        });
    }

    /// The summary replaces the prefix Anthropic signed each kept thinking
    /// block over. `None` means the reply itself is gone.
    #[test_case(reasoned_reply(ReasoningTransport::AnthropicMessages, Some(KEPT_REPLY)), Some(0) ; "an_anthropic_turn_loses_its_thinking")]
    #[test_case(reasoned_reply(ReasoningTransport::OpenAiResponses, Some(KEPT_REPLY)), Some(1) ; "an_openai_turn_keeps_its_reasoning")]
    #[test_case(reasoned_reply(ReasoningTransport::AnthropicMessages, None), None ; "a_thinking_only_reply_disappears")]
    #[test_case(Message { padding: true, ..reasoned_reply(ReasoningTransport::AnthropicMessages, None) }, Some(0) ; "padding_still_marks_the_empty_turn")]
    fn compaction_strips_the_thinking_its_summary_invalidates(
        reply: Message,
        kept_thinking: Option<usize>,
    ) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, _rx) = flume::unbounded();
            let mut history = History::new(vec![
                Message::user("first".into()),
                assistant_text("reply one"),
                Message::user("second".into()),
                reply,
            ]);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let kept = history.as_slice().get(KEPT_REPLY_INDEX).map(|message| {
                message
                    .content
                    .iter()
                    .filter(|block| block.is_thinking())
                    .count()
            });
            assert_eq!(kept, kept_thinking);
        });
    }

    /// The last block of a kind is in force until another replaces it, so the
    /// compacted transcript states each exactly once: kept in the tail, or
    /// restated after it with a row for the chat to draw.
    #[test_case(false, &["plan"]; "restated_plan")]
    #[test_case(true, &["plan"]; "retained_plan")]
    #[test_case(false, &[]; "restated_no_writer")]
    #[test_case(true, &[]; "retained_no_writer")]
    fn compaction_keeps_every_standing_reminder_in_force(
        tail_keeps_them: bool,
        available: &[&str],
    ) {
        smol::block_on(async {
            let mode = AgentMode::Plan(ACTIVE_PLAN.into());
            let reminders = [
                Message::observation(crate::prompt::ENVIRONMENT_PROMPT.to_owned()),
                Message::harness_notice(
                    crate::prompt::plan_mode_prompt(&mode, |name| available.contains(&name))
                        .unwrap(),
                    HarnessNotice::PlanMode,
                ),
            ];
            let observations = || reminders.iter().cloned();
            let previous =
                crate::prompt::plan_mode_prompt(&AgentMode::Plan(PREVIOUS_PLAN.into()), |_| true)
                    .unwrap();
            let mut messages = vec![
                Message::user("first".into()),
                Message::harness_notice(previous, HarnessNotice::PlanMode),
            ];
            messages.extend(observations());
            messages.extend([assistant_text("reply one"), Message::user("second".into())]);
            if tail_keeps_them {
                messages.extend(observations());
            }
            messages.push(assistant_text("reply two"));
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, rx) = flume::unbounded();
            let mut history = History::new(messages);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let injected: Vec<_> = rx
                .drain()
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::Injected { text, .. } => Some(text),
                    _ => None,
                })
                .collect();
            let expected: Vec<_> = reminders.iter().filter_map(Message::user_text).collect();
            let restated: &[&str] = if tail_keeps_them { &[] } else { &expected };
            assert_eq!(injected, restated);
            let standing: Vec<_> = history
                .as_slice()
                .iter()
                .filter(|message| message.is_observation())
                .filter_map(Message::user_text)
                .collect();
            assert_eq!(standing, expected);
            let plan = standing.last().unwrap();
            let last = history
                .as_slice()
                .iter()
                .rfind(|message| message.is_observation());
            assert_eq!(
                last.and_then(Message::developer_notice),
                Some(*plan),
                "{NOTICE_KEPT_TYPED}"
            );
            assert!(!plan.contains("`shell`"));
            assert!(!plan.contains(PREVIOUS_PLAN));
            assert!(!plan.contains("{plan_"));
        });
    }

    #[test_case(false; "summarized_reminder")]
    #[test_case(true; "retained_reminder")]
    fn prepared_compaction_publishes_only_fresh_reminders(tail_keeps_it: bool) {
        smol::block_on(async {
            let mut messages = vec![
                Message::user("first".into()),
                Message::observation(OLD_ENVIRONMENT.into()),
                assistant_text("reply one"),
                Message::user("second".into()),
            ];
            if tail_keeps_it {
                messages.push(Message::observation(OLD_ENVIRONMENT.into()));
            }
            messages.push(assistant_text("reply two"));
            let mut history = History::new(messages);
            let old_head = history.item_head();
            let old_epoch = history.epoch();
            let mirror = Arc::new(arc_swap::ArcSwap::from_pointee(history.snapshot().clone()));
            history = history.with_mirror(Arc::clone(&mirror));
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, rx) = flume::unbounded();
            let events = EventSender::new(raw_tx, 0);
            let model = default_model();
            let mut prepared = prepare(&provider, &model, &model, &history, None, &events).await;
            assert_eq!(history.item_head(), old_head);
            assert_eq!(mirror.load().epoch, old_epoch);
            assert!(
                rx.drain()
                    .all(|told| matches!(told.event, AgentEvent::RequestWait { .. }))
            );
            let policy = ModelPolicy::default();
            let tools = crate::tools::ToolFilter::Only(Vec::new());
            let state = crate::agent::StandingState {
                environment: Some(FRESH_ENVIRONMENT),
                space: &SpaceContext::detached().held(),
                instructions: None,
                memory: None,
                configuration: None,
                mode_notice: None,
                mode: &AgentMode::Build,
                autopilot: None,
                favorites: false,
                model_policy: &policy,
                mcp: None,
                helpers: Helpers::default(),
                tools: &tools,
            };
            let notices = state.collect(prepared.history.as_slice()).await;
            let epoch = prepared.history.epoch();
            prepared.refresh_reminders(notices);
            assert_eq!(prepared.history.epoch(), epoch);
            prepared
                .finish(
                    &mut history,
                    &events,
                    &AgentConfig::default(),
                    BackgroundReminderContext::default(),
                )
                .unwrap();
            assert_eq!(mirror.load().epoch, epoch);
            let events: Vec<_> = rx.drain().map(|envelope| envelope.event).collect();
            assert!(matches!(
                events.as_slice(),
                [AgentEvent::CompactionDone { rewrite_generation }, AgentEvent::TurnComplete(_), ..]
                    if *rewrite_generation == history.rewrite_generation()
            ));
            let injected: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::Injected { text, .. } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                injected
                    .iter()
                    .filter(|text| **text == FRESH_ENVIRONMENT)
                    .count(),
                1
            );
            assert!(!injected.contains(&OLD_ENVIRONMENT));
            assert!(
                injected
                    .iter()
                    .any(|text| text.contains(crate::prompt::RELOCATED_MARKER))
            );
            assert!(state.collect(history.as_slice()).await.is_empty());
            assert_eq!(provider.requests.lock().unwrap().len(), 1);
            let restored = History::restored(history.active_items().to_vec()).unwrap();
            assert_eq!(
                crate::agent::last_announced(
                    restored.as_slice(),
                    &[crate::prompt::ENVIRONMENT_MARKER]
                ),
                Some(FRESH_ENVIRONMENT),
            );
        });
    }

    #[test]
    fn abandoned_compaction_keeps_history_and_accounts_for_summary() {
        smol::block_on(async {
            let history =
                History::new(vec![Message::user("first".into()), assistant_text("reply")]);
            let epoch = history.epoch();
            let head = history.item_head();
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, rx) = flume::unbounded();
            let events = EventSender::new(raw_tx, 0);
            let model = default_model();
            drop(prepare(&provider, &model, &model, &history, None, &events).await);
            assert_eq!(history.epoch(), epoch);
            assert_eq!(history.item_head(), head);
            let events: Vec<_> = rx
                .drain()
                .map(|envelope| envelope.event)
                .filter(|event| !matches!(event, AgentEvent::RequestWait { .. }))
                .collect();
            assert!(matches!(
                events.as_slice(),
                [AgentEvent::ModelUsage {
                    purpose: LedgerPurpose::Compaction,
                    ..
                }]
            ));
        });
    }

    const LIST_SHOWN_ONCE: &str =
        "after a compaction the model sees each item of the current todo list once";
    const TODO_CALL: &str = "todo-call";
    const QUOTED_LIST_OPEN: &str = "{\"todos\"";
    const FORKED_CWD: &str = "/repo";

    fn todo(content: &str, status: TodoStatus) -> TodoItem {
        TodoItem {
            content: content.into(),
            status,
            priority: TodoPriority::Medium,
        }
    }

    fn first_todos() -> Vec<TodoItem> {
        vec![
            todo("design the limit", TodoStatus::InProgress),
            todo("write the docs", TodoStatus::Pending),
        ]
    }

    fn changed_todos() -> Vec<TodoItem> {
        vec![
            todo("design the limit", TodoStatus::Completed),
            todo("write the docs", TodoStatus::InProgress),
            todo("run the suite", TodoStatus::Pending),
        ]
    }

    fn commit_todo_call(history: &mut History, todos: Vec<TodoItem>) {
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(
                TODO_CALL,
                TODOWRITE_TOOL_NAME,
                serde_json::json!({ "todos": todos }),
            )],
            ..Default::default()
        });
        history.record_results(&[ToolDoneEvent {
            output: ToolOutput::TodoList(todos),
            is_error: false,
            ..ToolDoneEvent::error(TODO_CALL.into(), String::new())
        }]);
        history.push(tool_result_carrier(TODO_CALL));
    }

    /// The todo items `messages` show the model, in calls and in quoted lists.
    fn shown_todos(messages: &[Message]) -> Vec<TodoItem> {
        messages
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolUse { input, .. } => Some(input.clone()),
                ContentBlock::Text { text } => {
                    let quoted = &text[text.find(QUOTED_LIST_OPEN)?..=text.rfind('}')?];
                    Some(serde_json::from_str(quoted).unwrap())
                }
                _ => None,
            })
            .flat_map(|input: Value| todo_write::parse_list(&input).unwrap())
            .collect()
    }

    /// A prompt between the two compactions makes the second one keep the call
    /// that changed the list. Without it, that call is summarized as well.
    #[test_case(true ; "the_second_keeps_the_call_that_changed_it")]
    #[test_case(false ; "the_second_summarizes_the_call_that_changed_it")]
    fn each_compaction_leaves_the_current_todo_list_shown_once(prompted: bool) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![
                Ok(text_response(StopReason::EndTurn)),
                Ok(text_response(StopReason::EndTurn)),
            ]);
            let model = default_model();
            let config = AgentConfig::default();
            let (raw_tx, _rx) = flume::unbounded();
            let events = EventSender::new(raw_tx, 0);
            let mut history = History::new(vec![Message::user("work".into())]);
            commit_todo_call(&mut history, first_todos());

            compact(&provider, &model, &mut history, &events, &config, None)
                .await
                .unwrap();
            assert_eq!(
                shown_todos(history.as_slice()),
                first_todos(),
                "{LIST_SHOWN_ONCE}"
            );

            if prompted {
                history.push(Message::user("go on".into()));
            }
            commit_todo_call(&mut history, changed_todos());
            compact(&provider, &model, &mut history, &events, &config, None)
                .await
                .unwrap();
            let reopened = History::restored(history.active_items().to_vec()).unwrap();
            for history in [&history, &reopened] {
                assert_eq!(
                    shown_todos(history.as_slice()),
                    changed_todos(),
                    "{LIST_SHOWN_ONCE}"
                );
            }
        });
    }

    #[test]
    fn a_todo_list_changed_while_the_summary_was_written_is_the_one_shown() {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let model = default_model();
            let (raw_tx, _rx) = flume::unbounded();
            let events = EventSender::new(raw_tx, 0);
            let history =
                History::new(vec![Message::user("work".into())]).with_todos(Some(first_todos()));
            let prepared = prepare(&provider, &model, &model, &history, None, &events).await;
            let mut history = history.with_todos(Some(changed_todos()));

            prepared
                .finish(
                    &mut history,
                    &events,
                    &AgentConfig::default(),
                    BackgroundReminderContext::default(),
                )
                .unwrap();

            assert_eq!(
                shown_todos(history.as_slice()),
                changed_todos(),
                "{LIST_SHOWN_ONCE}"
            );
            assert_eq!(history.todos(), Some(changed_todos().as_slice()));
        });
    }

    fn forked(history: &History) -> History {
        let temp = TempDir::new().unwrap();
        let storage = StateDir::from_path(temp.path().join("state"));
        let mut source = StoredSession::new(CACHING_MODEL_SPEC, FORKED_CWD);
        source.replace_messages(history.active_items().to_vec());
        let id = SessionRef::generate();
        let target = ForkTarget::placed(&id, &source, None, None);
        History::restored(fork_stored_session(&storage, &source, target).unwrap()).unwrap()
    }

    fn resumed_subagent(history: &History) -> History {
        History::restored(History::new(history.as_slice().to_vec()).into_items()).unwrap()
    }

    #[test_case(forked ; "in_a_fork")]
    #[test_case(resumed_subagent ; "in_a_resumed_subagent")]
    fn a_todo_list_only_the_messages_tell_outlives_a_compaction(reopen: fn(&History) -> History) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![
                Ok(text_response(StopReason::EndTurn)),
                Ok(text_response(StopReason::EndTurn)),
            ]);
            let model = default_model();
            let config = AgentConfig::default();
            let (raw_tx, _rx) = flume::unbounded();
            let events = EventSender::new(raw_tx, 0);
            let mut history = History::new(vec![Message::user("work".into())]);
            commit_todo_call(&mut history, first_todos());
            compact(&provider, &model, &mut history, &events, &config, None)
                .await
                .unwrap();

            let mut reopened = reopen(&history);
            assert_eq!(reopened.todos(), None);
            compact(&provider, &model, &mut reopened, &events, &config, None)
                .await
                .unwrap();

            assert_eq!(
                shown_todos(reopened.as_slice()),
                first_todos(),
                "{LIST_SHOWN_ONCE}"
            );
        });
    }

    /// The transcript of a fork begins at the summary, so only the section in it tells what was
    /// asked before.
    #[test]
    fn a_fork_keeps_the_requirements_from_before_it() {
        smol::block_on(async {
            const EXTRACTED_IN_FORK: &str = "## Requirements\n- add the north wing";

            let provider = MockProvider::new(
                (0..3)
                    .map(|_| Ok(text_response(StopReason::EndTurn)))
                    .collect(),
            );
            let extracting = Arc::new(MockProvider::new(
                [EXTRACTED, EXTRACTED_IN_FORK, EXTRACTED_IN_FORK]
                    .map(|section| Ok(text_of(section)))
                    .into(),
            ));
            let extractor = SideModel {
                provider: extracting.clone(),
                model: default_model(),
            };
            let extractor = Some(&extractor);
            let model = default_model();
            let config = AgentConfig::default();
            let (raw_tx, _rx) = flume::unbounded();
            let events = EventSender::new(raw_tx, 0);
            let mut history = History::new(vec![Message::user("work".into())]);
            compact(&provider, &model, &mut history, &events, &config, extractor)
                .await
                .unwrap();

            let mut fork = forked(&history);
            for prompt in ["add the north wing", "add the south wing"] {
                fork.push(Message::user(prompt.into()));
                compact(&provider, &model, &mut fork, &events, &config, extractor)
                    .await
                    .unwrap();
            }

            let requests = extracting.requests.lock().unwrap();
            let sections_read: Vec<_> = requests
                .iter()
                .map(|request| {
                    let read = request[0].user_text().unwrap();
                    [EXTRACTED, EXTRACTED_IN_FORK].map(|section| read.contains(section))
                })
                .collect();
            assert_eq!(
                sections_read,
                [[false, false], [true, false], [false, true]],
                "each compaction in the fork reads the section of the summary before it"
            );
        });
    }

    /// Compaction starts a fresh chain, which leaves the turns it summarized in
    /// the store with nothing pointing at them. The seam is the only way a
    /// reader gets back to them, and it has to name the last turn the summary
    /// replaced rather than the head: the preserved tail is re-expanded below
    /// the summary, so naming the head would draw it on both sides of the
    /// border.
    /// A run can compact before it saved anything it opened with, and the
    /// archive is all that holds those turns then.
    #[test_case(true ; "saved_before_compacting")]
    #[test_case(false ; "never_saved_before_compacting")]
    fn compact_records_a_seam_the_transcript_crosses_and_the_request_does_not(saved: bool) {
        smol::block_on(async {
            const OLD: &str = "first";
            const RECENT: &str = "second";

            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, _rx) = flume::unbounded();
            let mut history = History::new(vec![
                Message::user(OLD.into()),
                assistant_text("reply one"),
                Message::user(RECENT.into()),
                assistant_text("reply two"),
            ]);
            let mut stored = if saved {
                history.active_items().to_vec()
            } else {
                Vec::new()
            };

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let snapshot = history.snapshot();
            caudra_providers::merge_history_items(
                &mut stored,
                &snapshot.archived,
                &snapshot.messages,
            )
            .unwrap();
            let head = history.item_head();

            let transcript = caudra_providers::transcript_history_items(&stored, head).unwrap();
            assert_eq!(
                user_turns(&transcript),
                [OLD, COMPACTION_ANCHOR, RECENT],
                "the reader must reach every turn exactly once"
            );

            let active = caudra_providers::active_history_items(&stored, head).unwrap();
            assert_eq!(
                user_turns(&active),
                [COMPACTION_ANCHOR, RECENT],
                "the request must still stop at the seam"
            );
        });
    }

    fn user_turns(items: &[caudra_providers::HistoryItem]) -> Vec<&str> {
        items
            .iter()
            .filter_map(|item| match &item.kind {
                caudra_providers::HistoryItemKind::User { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn compact_keeps_the_preserved_tail_tool_pair_valid() {
        smol::block_on(async {
            const RECENT: &str = "second";

            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, _rx) = flume::unbounded();
            let mut history = History::new(vec![
                Message::user("first".into()),
                tool_use("call-1"),
                tool_result_carrier("call-1"),
                Message::user(RECENT.into()),
                tool_use("call-2"),
                tool_result_carrier("call-2"),
            ]);

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let mut compacted = history.as_slice().to_vec();
            assert!(
                compacted.iter().any(|m| m.user_text() == Some(RECENT)),
                "the recent turn must survive"
            );
            assert!(
                !remove_orphaned_tool_results(&mut compacted),
                "the tail must not be cut mid tool round"
            );
        });
    }

    #[test_case(vec![Message::user("a".into()), assistant_text("b"), Message::user("c".into())], 2 ; "cuts_at_a_user_turn")]
    #[test_case(vec![Message::user("a".into()), assistant_text("b")], 2 ; "no_boundary_summarizes_everything")]
    #[test_case(vec![Message::user("a".into()), tool_use("t"), tool_result_carrier("t")], 3 ; "tool_result_carrier_is_not_a_boundary")]
    #[test_case(vec![Message::user("a".into()), assistant_text("b"), Message::synthetic("c".into())], 3 ; "synthetic_is_not_a_boundary")]
    #[test_case(vec![Message::user("a".into()), assistant_text("b"), Message::observation("c".into())], 3 ; "observation_is_not_a_boundary")]
    fn head_end_cuts_only_at_user_turns(messages: Vec<Message>, expected: usize) {
        assert_eq!(head_end(&messages, PRESERVE_RECENT_MIN_TOKENS), expected);
    }

    #[test]
    fn head_end_stops_at_the_budget() {
        let messages = vec![
            Message::user("oldest".into()),
            Message::user("filler ".repeat(4_000)),
            Message::user("newest".into()),
        ];
        assert_eq!(head_end(&messages, 20), 2);
    }

    #[test_case(false, false ; "fresh_history_gets_no_merge_rules")]
    #[test_case(true, true ; "prior_summary_gets_merge_rules")]
    fn summary_prompt_merges_a_prior_summary(prior: bool, expected: bool) {
        let mut summary = assistant_text("earlier summary");
        summary.is_compaction_summary = prior;
        let prompt = summary_prompt(
            &[Message::user("work".into()), summary],
            &AgentConfig::default(),
            SUMMARY_MIN_TOKENS,
        );

        assert!(prompt.starts_with(crate::prompt::COMPACTION_USER));
        assert_eq!(prompt.ends_with(crate::prompt::COMPACTION_MERGE), expected);
    }

    #[test_case(sized_model(32_000, 16_000), sized_model(32_000, 16_000) => 2_000 ; "a_small_window")]
    #[test_case(sized_model(200_000, 64_000), sized_model(200_000, 64_000) => 8_500 ; "a_normal_window")]
    #[test_case(sized_model(1_000_000, 64_000), sized_model(1_000_000, 64_000) => 10_000 ; "a_million_token_window")]
    #[test_case(sized_model(1_000_000, 64_000), small_context_model(200_000) => SMALL_REPLY_ALLOWANCE ; "a_writer_with_a_small_allowance")]
    #[test_case(sized_model(1_000_000, 64_000), input_budget_model(200_000) => SMALL_REPLY_ALLOWANCE ; "a_writer_whose_window_excludes_that_allowance")]
    fn the_summary_limit_follows_the_usable_window(chat_model: Model, writer: Model) -> u32 {
        summary_budget(usable_window(&chat_model, None), &writer)
    }

    /// The window of the model that goes on counts, whichever model writes and
    /// whichever way it is asked.
    #[test_case(sized_model(200_000, 64_000), sized_model(200_000, 64_000), false, "8500 tokens, about 4250 words" ; "in_the_trimmed_copy")]
    #[test_case(sized_model(200_000, 64_000), sized_model(200_000, 64_000), true, "8500 tokens, about 4250 words" ; "in_the_cached_conversation")]
    #[test_case(sized_model(1_000_000, 64_000), sized_model(32_000, 16_000), false, "2000 tokens, about 1000 words" ; "a_larger_model_writes")]
    #[test_case(sized_model(32_000, 16_000), sized_model(1_000_000, 64_000), false, "10000 tokens, about 5000 words" ; "a_smaller_model_writes")]
    fn the_summary_request_states_the_limit(
        writer: Model,
        chat_model: Model,
        cached: bool,
        limit: &str,
    ) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, _rx) = flume::unbounded();
            let history = History::new(vec![Message::user("work".into()), assistant_text("reply")]);
            let no_tools = serde_json::json!([]);
            let cache = cached.then(|| CachePrefix {
                system: "",
                tools: &no_tools,
                options: RequestOptions::for_purpose(
                    LedgerPurpose::Compaction.storage_name(),
                    &SpaceContext::detached(),
                ),
                cache_key: None,
                messages: history.as_slice(),
            });

            prepare(
                &provider,
                &writer,
                &chat_model,
                &history,
                cache,
                &EventSender::new(raw_tx, 0),
            )
            .await;

            let requests = provider.requests.lock().unwrap();
            let prompt = requests[0].last().unwrap().first_text_content().unwrap();
            assert_eq!(prompt.contains(CACHED_SUMMARY_TEXT_ONLY), cached);
            assert!(prompt.contains(limit), "{prompt}");
        });
    }

    #[test_case(vec![] ; "no_content")]
    #[test_case(vec![ContentBlock::Text { text: " \n".into() }] ; "blank_text")]
    fn compact_keeps_history_when_summary_has_no_text(content: Vec<ContentBlock>) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(StreamResponse {
                message: Message {
                    role: Role::Assistant,
                    content,
                    ..Default::default()
                },
                usage: TokenUsage::default(),
                stop_reason: Some(StopReason::EndTurn),
                ..Default::default()
            })]);
            const KEPT: &str = "first";
            let mut history = History::new(vec![Message::user(KEPT.into())]);
            let (raw_tx, _rx) = flume::unbounded();

            let err = compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .expect_err("empty summary must fail");

            assert!(matches!(err, AgentError::EmptySummary));
            assert_eq!(history.len(), 1);
            assert_eq!(history.as_slice()[0].user_text(), Some(KEPT));
        });
    }

    #[test]
    fn the_summary_keeps_no_thinking_signed_over_its_own_request() {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(StreamResponse {
                message: reasoned_reply(ReasoningTransport::AnthropicMessages, Some(SUMMARY_TEXT)),
                stop_reason: Some(StopReason::EndTurn),
                ..Default::default()
            })]);
            let mut history = History::new(vec![Message::user("work".into())]);
            let (raw_tx, _rx) = flume::unbounded();

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let summary = history
                .as_slice()
                .iter()
                .find(|message| message.is_compaction_summary)
                .expect("a summary");
            assert_eq!(summary.first_text_content(), Some(SUMMARY_TEXT));
            assert!(!summary.content.iter().any(ContentBlock::is_thinking));
        });
    }

    #[test]
    fn compact_applies_custom_instructions() {
        smol::block_on(async {
            const EXTRA: &str = "Record anything that belongs in plan.md";
            const POST: &str = "Re-read plan.md and agent.md";

            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let mut history = History::new(vec![Message::user("work".into())]);
            let (raw_tx, _rx) = flume::unbounded();
            let config = AgentConfig {
                compaction_instructions: Some(EXTRA.into()),
                post_compaction_instructions: Some(POST.into()),
                ..Default::default()
            };

            compact(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &config,
                None,
            )
            .await
            .unwrap();

            let requests = provider.requests.lock().unwrap();
            let summary_prompt = requests[0].last().unwrap();
            assert!(matches!(
                &summary_prompt.content[0],
                ContentBlock::Text { text }
                    if text.starts_with(crate::prompt::COMPACTION_USER) && text.ends_with(EXTRA)
            ));
            assert!(matches!(
                &history.as_slice().last().unwrap().content[0],
                ContentBlock::Text { text } if text == POST
            ));
        });
    }

    #[test_case(Some("  \n ".into()), None ; "whitespace_only_is_none")]
    #[test_case(Some("  keep plan.md ".into()), Some("keep plan.md") ; "trimmed")]
    fn normalize_instructions(raw: Option<String>, expected: Option<&str>) {
        assert_eq!(normalize(&raw), expected);
    }

    #[test]
    fn compact_preparation_removes_orphan_result_and_tool_image() {
        use std::sync::Arc;

        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let image = ContentBlock::Image {
                source: ImageSource::new(ImageMediaType::Png, Arc::from("aGVsbG8=")),
            };
            let mut orphan = Message {
                role: Role::User,
                content: vec![tool_result("orphan"), image.clone()],
                ..Default::default()
            };
            orphan.content.push(ContentBlock::Text {
                text: "keep text".into(),
            });
            let chat_image = Message {
                role: Role::User,
                content: vec![image],
                ..Default::default()
            };
            // The orphan carries a tool result, so no legal tail boundary exists
            // and the whole history is summarized.
            let mut history = History::new(vec![chat_image, orphan]);
            let (raw_tx, _rx) = flume::unbounded();

            compact_history(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                CompactionContext {
                    space: &SpaceContext::detached(),
                    cancel: &CancelToken::none(),
                    retry_now: &Nudge::default(),
                    config: &AgentConfig::default(),
                    extractor: None,
                    retention: None,
                    session: None,
                },
            )
            .await
            .unwrap()
            .result
            .unwrap();

            let requests = provider.requests.lock().unwrap();
            let request = &requests[0];
            assert!(
                !request
                    .iter()
                    .flat_map(|message| &message.content)
                    .any(|block| matches!(
                        block,
                        ContentBlock::ToolResult { .. } | ContentBlock::Image { .. }
                    ))
            );
            assert!(
                request.iter().flat_map(|message| &message.content).any(
                    |block| matches!(block, ContentBlock::Text { text } if text == "keep text")
                )
            );
            assert!(request.iter().flat_map(|message| &message.content).any(
                |block| matches!(block, ContentBlock::Text { text } if text == IMAGE_PLACEHOLDER)
            ));
        });
    }

    #[test_case(159_999, 0,       0,       0,      200_000, false ; "below_threshold")]
    #[test_case(160_000, 0,       0,       0,      200_000, true  ; "at_threshold")]
    #[test_case(100,     0,       0,       0,      100,     true  ; "tiny_context_window")]
    #[test_case(5_000,   165_000, 10_000,  0,      200_000, true  ; "cached_tokens_count_toward_overflow")]
    #[test_case(100_000, 0,       0,       80_000, 200_000, true  ; "output_tokens_count_toward_overflow")]
    #[test_case(262_144, 0,       0,       0,      262_144, true  ; "equal_context_and_max_output")]
    #[test_case(51_199,  0,       0,       0,      64_000,  false ; "small_window_below_scaled_threshold")]
    #[test_case(51_200,  0,       0,       0,      64_000,  true  ; "small_window_at_scaled_threshold")]
    fn overflow_detection(
        input: u64,
        cache_read: u64,
        cache_creation: u64,
        output: u64,
        ctx_window: u32,
        expected: bool,
    ) {
        let model = small_context_model(ctx_window);
        let usage = TokenUsage {
            input,
            output,
            cache_read,
            cache_creation,
            reasoning: 0,
        };
        assert_eq!(
            is_overflow(&usage, &model, AgentConfig::default().compaction_buffer),
            expected
        );
    }

    /// The reserve only has to cover estimation drift here, so the old 20%
    /// trigger at 297_600 must no longer compact.
    #[test_case(297_600, false ; "below_total_window_reserve")]
    #[test_case(334_799, false ; "below_scaled_threshold")]
    #[test_case(334_800, true  ; "at_scaled_threshold")]
    fn overflow_reserves_less_when_window_excludes_output(input: u64, expected: bool) {
        let model = input_budget_model(372_000);
        let usage = TokenUsage {
            input,
            ..Default::default()
        };
        assert_eq!(is_overflow(&usage, &model, None), expected);
    }

    #[test_case(CompactionBuffer::Tokens(10_000), 53_999, false ; "explicit_tokens_below")]
    #[test_case(CompactionBuffer::Tokens(10_000), 54_000, true  ; "explicit_tokens_honored")]
    #[test_case(CompactionBuffer::Percent(50),    32_000, true  ; "explicit_percent_at_threshold")]
    fn overflow_with_explicit_buffer(buffer: CompactionBuffer, input: u64, expected: bool) {
        let model = small_context_model(64_000);
        let usage = TokenUsage {
            input,
            ..Default::default()
        };
        assert_eq!(is_overflow(&usage, &model, Some(buffer)), expected);
    }

    const REPLY_ROOM_HELD_BACK: &str = "on a window the reply shares, compaction fires before the \
         prompt leaves less room than the reply may take, up to half the window";

    #[test_case(200_000, 64_000, false, None, 64_000 ; "an_allowance_above_the_default_raises_it")]
    #[test_case(200_000, SMALL_REPLY_ALLOWANCE, false, None, 40_000 ; "an_allowance_below_the_default_leaves_it")]
    #[test_case(200_000, 64_000, true, None, 20_000 ; "an_input_budget_ignores_the_allowance")]
    #[test_case(200_000, 64_000, false, Some(CompactionBuffer::Tokens(10_000)), 64_000 ; "an_explicit_buffer_below_the_allowance_is_raised")]
    #[test_case(200_000, 64_000, false, Some(CompactionBuffer::Percent(50)), 100_000 ; "an_explicit_buffer_above_the_allowance_stays")]
    #[test_case(8_192, 16_384, false, None, 4_096 ; "an_allowance_past_half_the_window_is_capped")]
    fn reserve_holds_back_the_reply_allowance(
        context_window: u32,
        max_output_tokens: u32,
        window_excludes_output: bool,
        buffer: Option<CompactionBuffer>,
        expected: u32,
    ) {
        let mut model = small_context_model(context_window);
        model.max_output_tokens = Some(max_output_tokens);
        model.window_excludes_output = window_excludes_output;
        assert_eq!(
            compaction_reserve(&model, buffer),
            expected,
            "{REPLY_ROOM_HELD_BACK}"
        );
    }

    /// An explicit buffer is the user's number, so it wins over the reserve the
    /// window would otherwise pick for itself.
    #[test_case(CompactionBuffer::Percent(50), 185_999, false ; "explicit_percent_below")]
    #[test_case(CompactionBuffer::Percent(50), 186_000, true  ; "explicit_percent_overrides_default")]
    fn explicit_buffer_overrides_input_budget_default(
        buffer: CompactionBuffer,
        input: u64,
        expected: bool,
    ) {
        let model = input_budget_model(372_000);
        let usage = TokenUsage {
            input,
            ..Default::default()
        };
        assert_eq!(is_overflow(&usage, &model, Some(buffer)), expected);
    }

    #[test]
    fn strip_images_replaces_with_placeholder() {
        use std::sync::Arc;
        let source = ImageSource::new(ImageMediaType::Png, Arc::from("abc"));
        let mut messages = vec![Message::user_with_images("hello".into(), vec![source])];
        strip_images(&mut messages);
        assert_eq!(messages[0].content.len(), 2);
        assert!(
            matches!(&messages[0].content[0], ContentBlock::Text { text } if text == IMAGE_PLACEHOLDER)
        );
        assert!(matches!(&messages[0].content[1], ContentBlock::Text { text } if text == "hello"));
    }

    #[test]
    fn strip_thinking_removes_thinking_blocks() {
        let mut messages = vec![Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::thinking("hmm".into(), Some("sig".into())),
                ContentBlock::Text {
                    text: "hello".into(),
                },
                ContentBlock::RedactedThinking {
                    data: "opaque".into(),
                },
            ],
            ..Default::default()
        }];
        strip_thinking(&mut messages);
        assert_eq!(messages[0].content.len(), 1);
        assert!(matches!(&messages[0].content[0], ContentBlock::Text { text } if text == "hello"));
    }

    #[test]
    fn strip_old_tool_results_keeps_newest() {
        let mut messages = vec![Message {
            role: Role::User,
            content: vec![
                ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "old result 1".into(),
                    is_error: false,
                    output_ref: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "t2".into(),
                    content: "old result 2".into(),
                    is_error: false,
                    output_ref: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "t3".into(),
                    content: "keep 1".into(),
                    is_error: false,
                    output_ref: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "t4".into(),
                    content: "keep 2".into(),
                    is_error: false,
                    output_ref: None,
                },
                ContentBlock::ToolResult {
                    tool_use_id: "t5".into(),
                    content: "keep 3".into(),
                    is_error: false,
                    output_ref: None,
                },
                ContentBlock::Text {
                    text: "keep me".into(),
                },
            ],
            ..Default::default()
        }];
        strip_old_tool_results(&mut messages, None);
        assert_eq!(messages[0].content.len(), 6);
        assert!(
            matches!(&messages[0].content[0], ContentBlock::ToolResult { content, tool_use_id, .. } if content == TOOL_RESULT_PLACEHOLDER && tool_use_id == "t1")
        );
        assert!(
            matches!(&messages[0].content[1], ContentBlock::ToolResult { content, tool_use_id, .. } if content == TOOL_RESULT_PLACEHOLDER && tool_use_id == "t2")
        );
        assert!(
            matches!(&messages[0].content[2], ContentBlock::ToolResult { content, tool_use_id, .. } if content == "keep 1" && tool_use_id == "t3")
        );
        assert!(
            matches!(&messages[0].content[3], ContentBlock::ToolResult { content, tool_use_id, .. } if content == "keep 2" && tool_use_id == "t4")
        );
        assert!(
            matches!(&messages[0].content[4], ContentBlock::ToolResult { content, tool_use_id, .. } if content == "keep 3" && tool_use_id == "t5")
        );
        assert!(
            matches!(&messages[0].content[5], ContentBlock::Text { text } if text == "keep me")
        );
    }

    #[test]
    fn strip_old_tool_results_uses_output_id_in_old_placeholder() {
        let output_ref = ToolOutputRef {
            id: SessionId::generate().legacy_base58().parse().unwrap(),
            byte_count: 10_000,
            line_count: 100,
        };
        let mut messages = vec![Message {
            role: Role::User,
            content: (0..4)
                .map(|index| ContentBlock::ToolResult {
                    tool_use_id: format!("t{index}"),
                    content: format!("result {index}"),
                    is_error: false,
                    output_ref: (index == 0).then(|| output_ref.clone()),
                })
                .collect(),
            ..Default::default()
        }];

        strip_old_tool_results(&mut messages, None);

        assert!(matches!(
            &messages[0].content[0],
            ContentBlock::ToolResult { content, output_ref: Some(actual), .. }
                if content.contains(&output_ref.id.to_string()) && actual == &output_ref
        ));
        assert!(matches!(
            &messages[0].content[1],
            ContentBlock::ToolResult { content, .. } if content == "result 1"
        ));
    }

    #[test]
    fn strip_old_tool_results_bounds_utf8_newest_result_by_bytes() {
        let output_ref = ToolOutputRef {
            id: SessionId::generate().legacy_base58().parse().unwrap(),
            byte_count: 5_000,
            line_count: 1,
        };
        let mut messages = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "newest".into(),
                content: format!("HEAD{}TAIL", "é".repeat(RETAINED_TOOL_RESULT_MAX_BYTES)),
                is_error: false,
                output_ref: Some(output_ref.clone()),
            }],
            ..Default::default()
        }];

        strip_old_tool_results(&mut messages, None);

        let ContentBlock::ToolResult { content, .. } = &messages[0].content[0] else {
            unreachable!();
        };
        assert!(content.len() <= RETAINED_TOOL_RESULT_MAX_BYTES);
        assert!(content.starts_with("HEAD"));
        assert!(content.ends_with("TAIL"));
        assert!(content.contains(&output_ref.id.to_string()));
        assert!(content.contains("Retain this ID in the resulting summary"));
        assert!(!content.contains("tool_output_"));
    }

    #[test]
    fn strip_old_tool_results_bounds_single_huge_newest_result_without_ref() {
        let mut messages = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "newest".into(),
                content: format!(
                    "head{}tail",
                    "x".repeat(RETAINED_TOOL_RESULT_MAX_BYTES * 100)
                ),
                is_error: false,
                output_ref: None,
            }],
            ..Default::default()
        }];

        strip_old_tool_results(&mut messages, None);

        assert!(matches!(
            &messages[0].content[0],
            ContentBlock::ToolResult { content, .. }
                if content.len() <= RETAINED_TOOL_RESULT_MAX_BYTES
                    && content.starts_with("head")
                    && content.ends_with("tail")
                    && content.contains("[tool result truncated for compaction; middle omitted]")
        ));
    }

    fn tool_use(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(id, "bash", serde_json::json!({}))],
            ..Default::default()
        }
    }

    fn tool_result(id: &str) -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: "output".into(),
            is_error: false,
            output_ref: None,
        }
    }

    #[test]
    fn compaction_carries_unique_current_and_prior_output_refs() {
        let current = ToolOutputRef {
            id: SessionId::generate().legacy_base58().parse().unwrap(),
            byte_count: 10,
            line_count: 1,
        };
        let prior = ToolOutputRef {
            id: SessionId::generate().legacy_base58().parse().unwrap(),
            byte_count: 20,
            line_count: 2,
        };
        let messages = [
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "call".into(),
                    content: "bounded".into(),
                    is_error: false,
                    output_ref: Some(current.clone()),
                }],
                ..Default::default()
            },
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: "summary".into(),
                }],
                retained_output_refs: vec![prior.clone(), current.clone()],
                ..Default::default()
            },
        ];

        assert_eq!(retained_output_refs(&messages), [current, prior]);
    }

    #[test]
    fn compaction_carries_tool_roots_and_prior_subagent_ids() {
        let messages = [
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::tool_use("task-direct", "task", serde_json::json!({})),
                    ContentBlock::tool_use("batch-root", "batch", serde_json::json!({})),
                    ContentBlock::tool_use("generic-root", "custom", serde_json::json!({})),
                ],
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "batch".into(),
                    content: "<task_metadata>\ntask_id: task-nested\n</task_metadata>".into(),
                    is_error: false,
                    output_ref: None,
                }],
                ..Default::default()
            },
            Message {
                retained_subagent_ids: vec!["task-prior".into(), "task-direct".into()],
                ..Default::default()
            },
        ];

        assert_eq!(
            retained_subagent_ids(&messages),
            ["batch-root", "generic-root", "task-direct", "task-prior"]
        );
    }

    #[test]
    fn compact_history_retries_without_reproduced_orphan() {
        smol::block_on(async {
            const TOOL_USE_ID: &str = "call_dMZDTpEfz2JxMvFbqFHua1Zy";

            let provider = MockProvider::new(vec![
                Err(AgentError::api(413, "prompt is too long")),
                Ok(text_response(StopReason::EndTurn)),
            ]);
            let mut history = History::new(vec![
                Message::user("request".into()),
                tool_use(TOOL_USE_ID),
                Message {
                    role: Role::User,
                    content: vec![tool_result(TOOL_USE_ID)],
                    ..Default::default()
                },
                assistant_text("reply"),
                Message::user("prompt".into()),
            ]);
            let (raw_tx, _rx) = flume::unbounded();

            compact_history(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                CompactionContext {
                    space: &SpaceContext::detached(),
                    cancel: &CancelToken::none(),
                    retry_now: &Nudge::default(),
                    config: &AgentConfig::default(),
                    extractor: None,
                    retention: None,
                    session: None,
                },
            )
            .await
            .unwrap()
            .result
            .unwrap();

            let requests = provider.requests.lock().unwrap();
            assert_eq!(requests.len(), 2);
            assert!(requests[0]
                .iter()
                .flat_map(|message| &message.content)
                .any(|block| matches!(block, ContentBlock::ToolResult { tool_use_id, .. } if tool_use_id == TOOL_USE_ID)));
            assert!(
                !requests[1]
                    .iter()
                    .flat_map(|message| &message.content)
                    .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
            );
        });
    }

    #[test]
    fn a_refused_summary_is_taken_back_and_no_refusal_is_summarized() {
        /// More than the tail keeps, so the turn is summarized.
        const LONG_REPLY_WORDS: usize = 20_000;
        smol::block_on(async {
            let reply = words(LONG_REPLY_WORDS);
            let refused = StreamResponse {
                stop_reason: Some(StopReason::Refusal),
                ..Default::default()
            };
            let provider =
                MockProvider::new(vec![Ok(refused), Ok(text_response(StopReason::EndTurn))]);
            let history = History::new(vec![
                Message::user("work".into()),
                refusal_marker(None),
                Message::user("work on".into()),
                assistant_text(&reply),
                Message::user(KEPT_PROMPT.into()),
            ]);
            let model = caching_model();
            let no_tools = serde_json::json!([]);
            let cache = CachePrefix {
                system: "",
                tools: &no_tools,
                options: RequestOptions::for_purpose(
                    LedgerPurpose::Compaction.storage_name(),
                    &SpaceContext::detached(),
                ),
                cache_key: None,
                messages: history.as_slice(),
            };
            let (raw_tx, events) = flume::unbounded();

            prepare(
                &provider,
                &model,
                &model,
                &history,
                Some(cache),
                &EventSender::new(raw_tx, 0),
            )
            .await;

            assert!(
                events
                    .drain()
                    .any(|envelope| matches!(envelope.event, AgentEvent::StreamReset))
            );
            let requests = provider.requests.lock().unwrap();
            let [_, trimmed] = requests.as_slice() else {
                panic!("{} requests", requests.len());
            };
            assert!(
                trimmed
                    .iter()
                    .any(|message| message.first_text_content() == Some(&reply))
            );
            assert!(!trimmed.iter().any(is_refusal_marker));
        });
    }

    /// Small enough that no round below stays outside the summarized head.
    const CRAMPED_WINDOW: u32 = 16_000;
    const ROUNDS: usize = 4;
    /// Makes a quarter of a request more than one round and less than two.
    const ROUND_WORDS: usize = 2_500;
    const EARLIER_SUMMARY_WORDS: usize = 400;
    const NEWER_REPLY_WORDS: usize = 100;

    fn words(count: usize) -> String {
        "word ".repeat(count)
    }

    fn refused() -> Result<StreamResponse, AgentError> {
        Err(AgentError::api(413, "prompt is too long"))
    }

    fn summarized_before(later: Vec<Message>) -> History {
        let mut summary = assistant_text(&words(EARLIER_SUMMARY_WORDS));
        summary.is_compaction_summary = true;
        let mut messages = vec![Message::synthetic(COMPACTION_ANCHOR.into()), summary];
        messages.extend(later);
        History::new(messages)
    }

    fn prompted_rounds() -> Vec<Message> {
        (0..ROUNDS)
            .flat_map(|round| {
                [
                    Message::user(round.to_string()),
                    assistant_text(&format!("{round} {}", words(ROUND_WORDS))),
                ]
            })
            .collect()
    }

    /// A run hears of its background work between its rounds.
    fn one_run(opening: Message, reply: &str, result: &str) -> Vec<Message> {
        let mut messages = vec![opening];
        for round in 0..ROUNDS {
            let id = round.to_string();
            let mut call = tool_use(&id);
            call.content
                .insert(0, ContentBlock::Text { text: reply.into() });
            messages.extend([
                call,
                Message {
                    role: Role::User,
                    content: vec![ContentBlock::ToolResult {
                        tool_use_id: id,
                        content: result.into(),
                        is_error: false,
                        output_ref: None,
                    }],
                    ..Default::default()
                },
                Message::observation(format!("[monitor] {round} failed")),
            ]);
        }
        messages
    }

    fn large_results_before_a_reply() -> Vec<Message> {
        let mut messages = one_run(Message::user("work".into()), "look", &words(ROUND_WORDS));
        messages.push(assistant_text(&words(NEWER_REPLY_WORDS)));
        messages
    }

    /// A controller can prepare a conversation that opens with what the assistant did.
    fn prepared_before_the_prompt() -> Vec<Message> {
        let mut messages = vec![
            tool_use("prepared"),
            tool_result_carrier("prepared"),
            assistant_text("ready"),
        ];
        messages.extend(one_run(
            Message::user("work".into()),
            &words(ROUND_WORDS),
            "output",
        ));
        messages
    }

    /// Where each message of `request` stood in the request before it.
    fn positions(request: &[Message], before: &[Message]) -> Vec<usize> {
        let content = |message: &Message| serde_json::to_value(&message.content).unwrap();
        request
            .iter()
            .map(|kept| {
                before
                    .iter()
                    .position(|sent| content(sent) == content(kept))
                    .unwrap()
            })
            .collect()
    }

    #[test_case(History::new(prompted_rounds()), &[2, 4, 5, 6, 7, 8] ; "of_several_prompts")]
    #[test_case(History::new(one_run(Message::user("work".into()), &words(ROUND_WORDS), "output")), &[0, 6, 7, 8, 9, 10, 11, 12, 13] ; "of_one_prompt_which_stays")]
    #[test_case(History::new(one_run(Message::observation("[monitor] build failed".into()), &words(ROUND_WORDS), "output")), &[0, 6, 7, 8, 9, 10, 11, 12, 13] ; "of_a_run_an_observation_opened")]
    #[test_case(History::new(prepared_before_the_prompt()), &[3, 9, 10, 11, 12, 13, 14, 15, 16] ; "of_a_conversation_that_opens_with_a_call")]
    #[test_case(summarized_before(prompted_rounds()), &[0, 1, 4, 6, 7, 8, 9, 10] ; "after_an_earlier_summary")]
    #[test_case(summarized_before(one_run(Message::synthetic(CONTINUE_OPENING.into()), &words(ROUND_WORDS), "output")), &[0, 1, 2, 8, 9, 10, 11, 12, 13, 14, 15] ; "after_an_earlier_summary_without_a_prompt")]
    #[test_case(summarized_before(large_results_before_a_reply()), &[0, 1, 2, 11, 12, 13, 14, 15, 16] ; "counting_the_results_that_go_with_a_call")]
    fn a_retry_drops_the_oldest_quarter(mut history: History, kept: &[usize]) {
        smol::block_on(async {
            let provider =
                MockProvider::new(vec![refused(), Ok(text_response(StopReason::EndTurn))]);
            let (raw_tx, _rx) = flume::unbounded();

            compact(
                &provider,
                &small_context_model(CRAMPED_WINDOW),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .unwrap();

            let requests = provider.requests.lock().unwrap();
            assert_eq!(positions(&requests[1], &requests[0]), kept);
        });
    }

    #[test_case(summarized_before(vec![Message::user("go on".into())]), &[3] ; "with_only_an_earlier_summary")]
    #[test_case(History::new(vec![Message::user("work".into()), assistant_text("reply")]), &[3] ; "with_only_a_prompt_and_its_reply")]
    #[test_case(History::new(vec![Message::user("work".into()), tool_use("call"), tool_result_carrier("call")]), &[4] ; "with_only_a_prompt_and_its_call")]
    #[test_case(History::new(prompted_rounds()), &[9, 6, 4] ; "after_every_retry")]
    fn a_request_that_never_fits_fails_the_compaction(
        mut history: History,
        messages_sent: &[usize],
    ) {
        smol::block_on(async {
            let provider = MockProvider::new(vec![refused(), refused(), refused()]);
            let before = (history.len(), history.epoch(), history.item_head());
            let (raw_tx, _rx) = flume::unbounded();

            let error = compact(
                &provider,
                &small_context_model(CRAMPED_WINDOW),
                &mut history,
                &EventSender::new(raw_tx, 0),
                &AgentConfig::default(),
                None,
            )
            .await
            .expect_err("no request fits");

            assert!(error.is_context_overflow());
            assert_eq!(
                (history.len(), history.epoch(), history.item_head()),
                before
            );
            let requests = provider.requests.lock().unwrap();
            assert_eq!(
                requests.iter().map(Vec::len).collect::<Vec<_>>(),
                messages_sent
            );
        });
    }

    #[test]
    fn compaction_keeps_observation_before_dependent_reply() {
        smol::block_on(async {
            let provider = MockProvider::new(vec![Ok(text_response(StopReason::EndTurn))]);
            let mut history = History::new(vec![
                Message::observation("[monitor] build failed".into()),
                Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: "I will fix it".into(),
                    }],
                    ..Default::default()
                },
            ]);
            let (raw_tx, _rx) = flume::unbounded();

            compact_history(
                &provider,
                &default_model(),
                &mut history,
                &EventSender::new(raw_tx, 0),
                CompactionContext {
                    space: &SpaceContext::detached(),
                    cancel: &CancelToken::none(),
                    retry_now: &Nudge::default(),
                    config: &AgentConfig::default(),
                    extractor: None,
                    retention: None,
                    session: None,
                },
            )
            .await
            .unwrap()
            .result
            .unwrap();

            let requests = provider.requests.lock().unwrap();
            assert!(requests[0][0].is_observation());
            assert!(matches!(requests[0][1].role, Role::Assistant));
        });
    }

    fn caching_model() -> Model {
        let mut model = Model::from_spec(CACHING_MODEL_SPEC).unwrap();
        model.pricing.cache_read = CACHE_READ_RATE;
        model
    }

    fn uncached_model() -> Model {
        let mut model = caching_model();
        model.pricing = ModelPricing::ZERO;
        model
    }

    #[test_case(caching_model(), caching_model(), true ; "the_chat_model_that_caches")]
    #[test_case(Model::from_spec(OTHER_MODEL_SPEC).unwrap(), caching_model(), false ; "another_model")]
    #[test_case(uncached_model(), uncached_model(), false ; "a_model_without_cache_pricing")]
    fn only_the_caching_chat_model_reads_its_cache(compaction: Model, chat: Model, reads: bool) {
        assert_eq!(reads_chat_cache(&compaction, &chat), reads);
    }

    /// `prior` user messages before the cut and `kept` in the tail begin with
    /// [`KEPT_PROMPT`]; the tail starts at the first of the kept ones.
    #[test_case(0, 1, false ; "a_unique_first_kept_message")]
    #[test_case(0, 2, true ; "a_repeat_in_the_tail")]
    #[test_case(1, 1, true ; "a_repeat_before_the_cut")]
    fn cached_prompt_quotes_where_the_kept_tail_starts(prior: usize, kept: usize, counted: bool) {
        let mut messages = vec![Message::user("first".into())];
        for _ in 0..prior {
            messages.push(assistant_text("reply"));
            messages.push(Message::user(KEPT_PROMPT.into()));
        }
        messages.push(assistant_text("reply"));
        let head_end = messages.len();
        for _ in 0..kept {
            messages.push(Message::user(KEPT_PROMPT.into()));
            messages.push(assistant_text("reply"));
        }

        let prompt = cached_summary_prompt(
            &messages,
            head_end,
            &AgentConfig::default(),
            SUMMARY_MIN_TOKENS,
        )
        .unwrap();

        assert!(prompt.contains(crate::prompt::COMPACTION_USER));
        assert!(prompt.contains(CACHED_SUMMARY_TEXT_ONLY));
        assert!(prompt.contains(KEPT_TAIL_NOTICE));
        assert!(prompt.ends_with(&format!("<kept-from>\n{KEPT_PROMPT}\n</kept-from>")));
        assert_eq!(prompt.contains(&repeated_quote_notice(kept)), counted);
    }

    #[test]
    fn cached_prompt_over_the_whole_conversation_names_no_tail() {
        let messages = vec![Message::user("first".into()), assistant_text("reply")];
        let prompt = cached_summary_prompt(
            &messages,
            messages.len(),
            &AgentConfig::default(),
            SUMMARY_MIN_TOKENS,
        )
        .unwrap();
        assert!(!prompt.contains(KEPT_TAIL_NOTICE));
    }

    #[test]
    fn cached_prompt_needs_text_to_quote() {
        let messages = vec![
            Message::user("first".into()),
            assistant_text("reply"),
            Message {
                role: Role::User,
                content: vec![ContentBlock::Image {
                    source: ImageSource::new(ImageMediaType::Png, Arc::from(IMAGE_DATA)),
                }],
                ..Default::default()
            },
        ];
        assert_eq!(
            cached_summary_prompt(&messages, 2, &AgentConfig::default(), SUMMARY_MIN_TOKENS),
            None
        );
    }
}
