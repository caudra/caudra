use std::collections::HashMap;
use std::mem;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use caudra_providers::provider::{Provider, RefusedRequest};
use caudra_providers::provider_accounts::{
    Failover, ProviderAccountExhaustion, RefusedProviderAccount, Reroute,
};
use caudra_providers::retry::{Budget, MAX_RETRIES, RetryDecision, RetryState};
use caudra_providers::{
    Billing, CacheKey, ContentBlock, MAX_TOOL_INPUT_BYTES, Message, Model, ProviderEvent,
    ReasoningSource, RequestOptions, StopReason, StreamResponse,
};
use caudra_storage::log::target;
use caudra_storage::usage_ledger::LedgerPurpose;
use caudra_terminal_host::status::StallCause;
use serde_json::Value;
use smol::Timer;
use tracing::{info, warn};

use super::call_ids::CallIds;
use super::live_switch::LiveSwitch;
use super::speculative::SpeculativeRuns;
use super::tool_body::BodyStream;
use super::tool_delegation::{Delegated, DelegationStream};
use super::tool_preview;
use super::tool_roster::RosterStream;
use super::tool_todos::TodoStream;
use crate::cancel::CancelToken;
use crate::nudge::Nudge;
use crate::provider_stall::{STALL_AFTER, outlasts_a_hiccup};
use crate::speed::{SLOW_WITHOUT_HISTORY, SpeedModels};
use crate::tools::native::{batch, todo_write};
use crate::types::{BatchToolEntry, Delegation, PatchedFile, ProviderStall, RequestWait, TodoItem};
use crate::{AgentError, AgentEvent, EventSender};

const FUNCTIONS_PREFIX: &str = "functions.";

const EVENT_RETRY: &str = "provider_retry";
const EVENT_RETRY_EXHAUSTED: &str = "provider_retry_exhausted";
const EVENT_RETRY_RECOVERED: &str = "provider_retry_recovered";
const EVENT_REQUEST_FAILED: &str = "provider_request_failed";
const EVENT_REQUEST_FINISHED: &str = "provider_request_finished";
const UNREPRESENTABLE_RETRY_DELAY: &str = "unrepresentable_delay";
/// How often an account may refuse a request before the request waits. A second
/// refusal is no circle yet: its block can run out while another account is asked.
const REFUSALS_BEFORE_A_WAIT: usize = 2;
const OUTCOME_OK: &str = "ok";
const OUTCOME_ERROR: &str = "error";
const OUTCOME_CANCELLED: &str = "cancelled";
const OUTCOME_GIVEN_UP: &str = "given_up";

/// GPT models sometimes emit `functions.<name>`, a Codex training habit.
/// Stripped here at the provider boundary so no raw name enters the agent;
/// the batch plugin mirrors the rule in Lua.
pub(crate) fn canonical_tool_name(name: &str) -> &str {
    name.strip_prefix(FUNCTIONS_PREFIX).unwrap_or(name)
}

fn canonicalize_tool_names(message: &mut Message) {
    for block in &mut message.content {
        if let ContentBlock::ToolUse { name, .. } = block {
            *name = canonical_tool_name(name).to_owned();
        }
    }
}

/// Streamed assistant text plus one duration per contiguous run of thinking
/// deltas, in emission order, and the ids the stream's calls went by.
struct ForwardedStream {
    streamed: String,
    reasoning: Vec<ForwardedReasoning>,
    forwarded: bool,
    refused: Option<Box<RefusedProviderAccount>>,
    call_ids: CallIds,
}

/// What one fragment changed on screen, if anything.
#[derive(Default)]
struct Changed {
    preview: Option<String>,
    size: Option<String>,
    body: Option<String>,
    roster: Option<Vec<BatchToolEntry>>,
    todos: Option<Vec<TodoItem>>,
    patch: Option<Vec<PatchedFile>>,
    /// One per delegating call the fragment moved: the call itself, or the
    /// `batch` children writing their briefs.
    delegations: Vec<Delegation>,
    /// The `batch` children whose arguments the fragment finished, whole.
    /// Dispatched after the fragment's own event has gone out, so a child's
    /// first progress never arrives before the row it belongs to.
    ready: Vec<(usize, String)>,
}

/// The argument JSON of one tool call as it arrives, kept only until the
/// preview it feeds can no longer change.
struct PendingInput {
    execution: InputFrame,
    name: String,
    json: String,
    preview: Option<String>,
    /// The preview is final: either its value closed or the buffer outgrew
    /// what is worth scanning. Nothing more is parsed after this.
    settled: bool,
    /// Present only for the tools whose argument is a file body, which are the
    /// only ones with a size worth narrating.
    body: Option<BodyStream>,
    /// The last size published, so a body does not repaint the row per token.
    size: Option<String>,
    /// Present only for `batch`, whose whole argument is a list of other calls.
    roster: Option<RosterStream>,
    /// Present only for `todo_write`, whose whole argument is the list.
    todos: Option<TodoStream>,
    /// Present only for `task`, whose brief opens a chat before it runs.
    delegation: Option<DelegationStream>,
    /// The call's own id, so a delegation can name the chat its subagent will
    /// publish under.
    id: String,
    /// The session's directory, which a previewed path is named from.
    root: Option<Arc<Path>>,
}

impl PendingInput {
    fn new(id: String, name: String, dispatching: bool, root: Option<Arc<Path>>) -> Self {
        Self {
            execution: InputFrame::default(),
            body: BodyStream::new(&name),
            roster: RosterStream::new(&name, dispatching, root.clone()),
            todos: TodoStream::new(&name),
            delegation: DelegationStream::new(&name),
            name,
            id,
            json: String::new(),
            preview: None,
            settled: false,
            size: None,
            root,
        }
    }

    /// The headline settles long before a file body finishes arriving, so the
    /// body reader keeps taking fragments the preview has stopped caring about.
    fn absorb(&mut self, delta: &str) -> Changed {
        // A todo list is its own headline, counted the way the started call
        // counts it, so the header does not move when the call runs.
        if let Some(stream) = self.todos.as_mut() {
            let Some(items) = stream.absorb(delta) else {
                return Changed::default();
            };
            return Changed {
                preview: self.published(todo_write::header(items.len())),
                todos: Some(items),
                ..Changed::default()
            };
        }
        // A batch has no headline of its own to scan for: its children are the
        // headline, and the count they add up to is what the row says.
        if self.roster.is_some() {
            let rostered = self
                .roster
                .as_mut()
                .map(|roster| roster.absorb(delta))
                .unwrap_or_default();
            let delegations = rostered
                .delegated
                .into_iter()
                .map(|(index, delegated)| {
                    delegation(batch::child_tool_use_id(Some(&self.id), index), delegated)
                })
                .collect();
            let ready = rostered.ready;
            let Some(entries) = rostered.entries else {
                return Changed {
                    delegations,
                    ready,
                    ..Changed::default()
                };
            };
            return Changed {
                preview: self.published(batch::roster_header(entries.len())),
                roster: Some(entries),
                delegations,
                ready,
                ..Changed::default()
            };
        }
        let delegations = self
            .delegation
            .as_mut()
            .and_then(|stream| stream.absorb(delta))
            .map(|delegated| vec![delegation(self.id.clone(), delegated)])
            .unwrap_or_default();
        let preview = self.absorb_preview(delta);
        let Some(stream) = self.body.as_mut() else {
            return Changed {
                preview,
                delegations,
                ..Changed::default()
            };
        };
        let body = stream.absorb(delta);
        let label = tool_preview::size_label(stream.lines());
        // A call earns its header one way or the other: a patch is named by
        // the envelope its body reader decodes, everything else by the prefix
        // of its arguments.
        let named = stream.header();
        let patch = stream.files();
        let size = label.filter(|label| self.size.as_ref() != Some(label));
        if let Some(size) = &size {
            self.size = Some(size.clone());
        }
        Changed {
            preview: named.and_then(|header| self.published(header)).or(preview),
            size,
            body,
            patch,
            delegations,
            ..Changed::default()
        }
    }

    fn absorb_preview(&mut self, delta: &str) -> Option<String> {
        if self.settled {
            return None;
        }
        self.json.push_str(delta);
        let Some(preview) = tool_preview::preview_for(&self.name, &self.json, self.root.as_deref())
        else {
            self.settled = tool_preview::past_scan_cap(self.json.len());
            return None;
        };
        // A preview built from several arguments need never complete: the last
        // of them can trail a body long enough to outrun the scan. Giving up at
        // the cap is what keeps the buffer from following the body.
        self.settled = preview.complete || tool_preview::past_scan_cap(self.json.len());
        if self.settled {
            self.json = String::new();
        }
        self.published(preview.text)
    }

    /// `Some` only for a header that is not the one already on screen, so a
    /// fragment costs a repaint only when it changed the row.
    fn published(&mut self, header: String) -> Option<String> {
        (self.preview.as_deref() != Some(header.as_str())).then(|| {
            self.preview = Some(header.clone());
            header
        })
    }
}

#[derive(Default)]
struct InputFrame {
    raw: String,
    depth: usize,
    quoted: bool,
    escaped: bool,
    container: bool,
    stopped: bool,
}

impl InputFrame {
    fn absorb(&mut self, delta: &str) -> Option<Value> {
        if self.stopped {
            return None;
        }
        if self.raw.len().saturating_add(delta.len()) > MAX_TOOL_INPUT_BYTES {
            self.stopped = true;
            self.raw.clear();
            return None;
        }
        let mut boundary = false;
        for c in delta.chars() {
            if self.quoted {
                if self.escaped {
                    self.escaped = false;
                } else if c == '\\' {
                    self.escaped = true;
                } else if c == '"' {
                    self.quoted = false;
                }
            } else {
                match c {
                    '"' => self.quoted = true,
                    '{' | '[' => {
                        self.container = true;
                        self.depth += 1;
                    }
                    '}' | ']' => {
                        self.depth = self.depth.saturating_sub(1);
                        boundary |= self.depth == 0;
                    }
                    _ => {}
                }
            }
        }
        self.raw.push_str(delta);
        if !boundary || !self.container {
            return None;
        }
        let input = serde_json::from_str(&self.raw).ok()?;
        self.stopped = true;
        self.raw.clear();
        Some(input)
    }
}

/// Names a decoded brief with the id the subagent it opens will publish under.
fn delegation(parent_tool_use_id: String, delegated: Delegated) -> Delegation {
    Delegation {
        parent_tool_use_id,
        name: delegated.name,
        prompt: delegated.prompt,
        task_id: delegated.task_id,
    }
}

#[derive(Debug)]
pub(crate) struct ForwardedReasoning {
    pub(crate) text: String,
    pub(crate) duration: Duration,
}

/// Tells whoever draws the prefill bar that the request it measured stopped prefilling: its
/// answer started, or it ended, failed, was cancelled, or reset.
fn prefill_ended() -> AgentEvent {
    AgentEvent::PromptProgress {
        processed: 0,
        total: 0,
        cache: 0,
    }
}

/// A request nothing came back for yet, as the user is told of it.
#[derive(Clone)]
struct SilentRequest {
    wait: RequestWait,
    sent_at: Instant,
    answered: Arc<AtomicBool>,
    stall: StallWatch,
}

impl SilentRequest {
    async fn new(model: &Model, stall: StallWatch) -> Self {
        let slow_after = match SpeedModels::installed() {
            Some(models) => {
                let (provider, id) = (model.provider.clone(), model.id.clone());
                smol::unblock(move || models.slow_after(&provider, &id)).await
            }
            None => SLOW_WITHOUT_HISTORY,
        };
        Self {
            wait: RequestWait {
                provider: model.provider_display_name(),
                model: model.id.clone(),
                accepted: false,
                elapsed_ms: 0,
                slow_after_ms: millis(slow_after),
            },
            sent_at: Instant::now(),
            answered: Arc::default(),
            stall,
        }
    }

    fn sent(&self) -> Self {
        Self {
            sent_at: Instant::now(),
            answered: Arc::default(),
            ..self.clone()
        }
    }

    /// Resolves once the user gives up on the request: they send it again, which counts only
    /// after it got slow, so a second click on a retry cannot repeat the request it started, or
    /// they pick another model. Never once output came.
    async fn given_up(&self, retry_now: &Nudge, live: Option<&LiveSwitch>) {
        loop {
            let nudged = retry_now.listen();
            let changed = live.map(LiveSwitch::listen);
            if self.is_silent() && live.is_some_and(|live| live.pending_model().is_some()) {
                return;
            }
            let resend = futures_lite::future::race(
                async {
                    nudged.await;
                    true
                },
                async {
                    match changed {
                        Some(changed) => changed.await,
                        None => std::future::pending().await,
                    }
                    false
                },
            )
            .await;
            if resend && self.is_silent() && self.is_slow() {
                return;
            }
        }
    }

    fn is_silent(&self) -> bool {
        !self.answered.load(Ordering::Acquire)
    }

    fn is_slow(&self) -> bool {
        millis(self.sent_at.elapsed()) >= self.wait.slow_after_ms
    }

    fn slow_timer(&self) -> Timer {
        Timer::at(self.sent_at + Duration::from_millis(self.wait.slow_after_ms))
    }

    /// Told as the request is sent, once the provider accepts it, and once it got slow.
    fn event(&self) -> AgentEvent {
        AgentEvent::RequestWait {
            wait: Some(Box::new(RequestWait {
                elapsed_ms: millis(self.sent_at.elapsed()),
                ..self.wait.clone()
            })),
        }
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Only Anthropic's SSE parser exposes reasoning block boundaries, so the
/// durations are timed here instead, where every provider looks the same: a
/// run starts on the first thinking delta and ends when anything else
/// arrives or the stream closes.
async fn forward_provider_events(
    prx: flume::Receiver<ProviderEvent>,
    event_tx: Option<&EventSender>,
    progress_only: bool,
    speculative: Option<Arc<SpeculativeRuns>>,
    mut call_ids: CallIds,
    root: Option<Arc<Path>>,
    mut silent: Option<SilentRequest>,
) -> ForwardedStream {
    let mut streamed = String::new();
    let mut reasoning = Vec::new();
    let mut forwarded = false;
    let mut refused = None;
    let mut prefilling = false;
    let mut prefill_over = false;
    let mut reasoning_text = String::new();
    let mut run_started: Option<Instant> = None;
    let mut pending_inputs: HashMap<String, PendingInput> = HashMap::new();
    let mut aliases = None;
    let mut slow = silent.as_ref().map(SilentRequest::slow_timer);
    loop {
        let received = futures_lite::future::race(async { Some(prx.recv_async().await) }, async {
            match slow.as_mut() {
                Some(timer) => timer.await,
                None => std::future::pending().await,
            };
            None
        })
        .await;
        let mut pe = match received {
            Some(Ok(event)) => event,
            Some(Err(_)) => break,
            None => {
                slow = None;
                if !prefilling
                    && let (Some(silent), Some(tx)) = (&silent, event_tx)
                    && tx.send(silent.event()).is_err()
                {
                    break;
                }
                continue;
            }
        };
        if matches!(pe, ProviderEvent::ResponseHead) {
            if let Some(silent) = silent.as_mut().filter(|silent| !silent.wait.accepted) {
                silent.wait.accepted = true;
                if let Some(tx) = event_tx
                    && tx.send(silent.event()).is_err()
                {
                    break;
                }
            }
            continue;
        }
        call_ids.translate(&mut pe);
        if let ProviderEvent::ToolAliases { aliases: current } = pe {
            if let Some(runs) = &speculative {
                runs.set_aliases(current.clone());
            }
            aliases = current;
            continue;
        }
        if let ProviderEvent::ProviderAccountRefused(account) = pe {
            refused = Some(account);
            continue;
        }
        if let ProviderEvent::ProviderAccountRouted {
            provider_account,
            switch,
        } = pe
        {
            if !progress_only
                && let Some(tx) = event_tx
                && tx
                    .send(AgentEvent::ProviderAccountRouted {
                        provider_account,
                        switch,
                    })
                    .is_err()
            {
                break;
            }
            continue;
        }
        let prefill = match &pe {
            ProviderEvent::PromptProgress {
                processed, total, ..
            } => Some(processed < total),
            _ => None,
        };
        // A ping after the prefill ended would draw a bar no second end clears.
        if prefill.is_some() && prefill_over {
            continue;
        }
        if prefill.is_none() && mem::take(&mut prefilling) {
            prefill_over = true;
            if let Some(tx) = event_tx
                && tx.send(prefill_ended()).is_err()
            {
                break;
            }
        }
        if prefill.is_none()
            && let Some(silent) = silent.take()
        {
            silent.answered.store(true, Ordering::Release);
            if let Some(tx) = event_tx
                && tx.send(AgentEvent::RequestWait { wait: None }).is_err()
            {
                break;
            }
            silent.stall.over(event_tx);
        }
        if let ProviderEvent::ThinkingDelta { text } = &pe {
            run_started.get_or_insert_with(Instant::now);
            reasoning_text.push_str(text);
        } else if matches!(pe, ProviderEvent::ThinkingProgress { .. }) {
            run_started.get_or_insert_with(Instant::now);
        } else if matches!(pe, ProviderEvent::PromptProgress { .. }) {
            // A prefill ping is transport, not content. Ending the run on one
            // would split a single thinking block into several, and only the
            // first of those is paired with it, so a minute of reasoning would
            // be recorded as the millisecond before the first ping.
        } else if let Some(started) = run_started.take()
            && !reasoning_text.is_empty()
        {
            reasoning.push(ForwardedReasoning {
                text: mem::take(&mut reasoning_text),
                duration: started.elapsed(),
            });
        }
        let forward = !progress_only || matches!(&pe, ProviderEvent::PromptProgress { .. });
        // The call whose children this fragment finished, and the children
        // themselves. Dispatched below, once the row they report on exists.
        let mut ready = (String::new(), Vec::new());
        let mut top_ready = None;
        let ae = match pe {
            ProviderEvent::ToolAliases { .. }
            | ProviderEvent::ProviderAccountRefused(_)
            | ProviderEvent::ProviderAccountRouted { .. }
            | ProviderEvent::ResponseHead => continue,
            ProviderEvent::ToolInputReady {
                id,
                name,
                input,
                invalid_input,
            } => {
                let name = canonical_tool_name(&name);
                let name = aliases
                    .as_ref()
                    .and_then(|aliases| aliases.get(name))
                    .map(String::as_str)
                    .unwrap_or(name)
                    .to_owned();
                if !pending_inputs.contains_key(&id) {
                    if forward && let Some(tx) = event_tx {
                        if tx
                            .send(AgentEvent::ToolPending {
                                id: id.clone(),
                                name: name.clone(),
                            })
                            .is_err()
                        {
                            break;
                        }
                        forwarded = true;
                    }
                    let mut pending =
                        PendingInput::new(id.clone(), name.clone(), false, root.clone());
                    let delta = input.to_string();
                    let changed = pending.absorb(&delta);
                    if forward
                        && let Some(tx) = event_tx
                        && tx
                            .send(AgentEvent::ToolInputDelta {
                                id: id.clone(),
                                name: name.clone(),
                                delta,
                                preview: changed.preview,
                                size: changed.size,
                                body: changed.body,
                                roster: changed.roster,
                                todos: changed.todos,
                                patch: changed.patch,
                                delegations: changed.delegations,
                                complete: true,
                            })
                            .is_err()
                    {
                        break;
                    }
                    pending_inputs.insert(id.clone(), pending);
                }
                if let Some(runs) = &speculative {
                    runs.register(&id, &name);
                    if invalid_input.is_none() {
                        runs.ready(&id, &name, input);
                    }
                }
                continue;
            }
            ProviderEvent::TextDelta { text } => {
                streamed.push_str(&text);
                AgentEvent::TextDelta { text }
            }
            ProviderEvent::ThinkingDelta { text } => AgentEvent::ThinkingDelta { text },
            ProviderEvent::ThinkingProgress { estimated_tokens } => {
                AgentEvent::ThinkingProgress { estimated_tokens }
            }
            ProviderEvent::ThinkingBoundary => AgentEvent::ThinkingBoundary,
            ProviderEvent::ToolUseStart {
                id,
                name,
                source_ordinal,
            } => {
                let name = canonical_tool_name(&name);
                let name = aliases
                    .as_ref()
                    .and_then(|aliases| aliases.get(name))
                    .map(String::as_str)
                    .unwrap_or(name)
                    .to_owned();
                if pending_inputs.contains_key(&id) {
                    continue;
                }
                if let Some(runs) = &speculative {
                    runs.register_source(&id, &name, source_ordinal);
                }
                pending_inputs.insert(
                    id.clone(),
                    PendingInput::new(
                        id.clone(),
                        name.clone(),
                        speculative.is_some(),
                        root.clone(),
                    ),
                );
                AgentEvent::ToolPending { id, name }
            }
            ProviderEvent::ToolInputDelta { id, delta } => {
                // A provider can emit a fragment before it has a name to
                // announce, leaving nothing to preview and nothing to attach
                // the preview to.
                let Some(pending) = pending_inputs.get_mut(&id) else {
                    continue;
                };
                let changed = pending.absorb(&delta);
                if let Some(input) = pending.execution.absorb(&delta) {
                    top_ready = Some((id.clone(), pending.name.clone(), input));
                }
                ready = (id.clone(), changed.ready);
                AgentEvent::ToolInputDelta {
                    id,
                    name: pending.name.clone(),
                    delta,
                    preview: changed.preview,
                    size: changed.size,
                    body: changed.body,
                    roster: changed.roster,
                    todos: changed.todos,
                    patch: changed.patch,
                    delegations: changed.delegations,
                    complete: top_ready.is_some(),
                }
            }
            ProviderEvent::PromptProgress {
                processed,
                total,
                cache,
            } => AgentEvent::PromptProgress {
                processed,
                total,
                cache,
            },
        };
        if forward && let Some(event_tx) = event_tx {
            if event_tx.send(ae).is_err() {
                break;
            }
            forwarded = true;
            prefilling = prefill.unwrap_or(prefilling);
        }
        // After the send, never before it: the row a child reports on is
        // published by this fragment's own event, and the queue is ordered, so
        // an already-sent roster cannot be overtaken by a child the next line
        // starts.
        let (batch_id, children) = ready;
        if let Some(runs) = speculative.as_ref() {
            for (index, element) in children {
                runs.start(&batch_id, index, &element);
            }
            if let Some((id, name, input)) = top_ready {
                runs.ready(&id, &name, input);
            }
        }
    }
    if prefilling && let Some(tx) = event_tx {
        let _ = tx.send(prefill_ended());
    }
    if silent.is_some()
        && let Some(tx) = event_tx
    {
        let _ = tx.send(AgentEvent::RequestWait { wait: None });
    }
    if let Some(started) = run_started
        && !reasoning_text.is_empty()
    {
        reasoning.push(ForwardedReasoning {
            text: reasoning_text,
            duration: started.elapsed(),
        });
    }
    ForwardedStream {
        streamed,
        reasoning,
        forwarded,
        refused,
        call_ids,
    }
}

/// Providers append visible thinking blocks in the order their deltas arrive.
/// Opaque blocks have no deltas, so they must not consume a timed run.
fn attach_reasoning_durations(message: &mut Message, durations: &[Duration]) {
    let blocks = message
        .content
        .iter_mut()
        .filter_map(|block| match block {
            ContentBlock::Thinking {
                thinking,
                duration_ms,
                ..
            } if !thinking.is_empty() => Some(duration_ms),
            _ => None,
        })
        .take(durations.len());
    for (slot, duration) in blocks.zip(durations) {
        *slot = Some(duration.as_millis().min(u128::from(u64::MAX)) as u64);
    }
}

/// Cancelling mid-stream carries the text the user still sees on screen,
/// so the caller can keep it in history. A cancel during the retry backoff
/// carries nothing: the `Retry` event already made the view drop the failed
/// attempt's text (`stream_reset`), and history must agree with the view.
#[derive(Debug)]
pub(crate) enum StreamError {
    Partial {
        response: Box<StreamResponse>,
        error: AgentError,
    },
    Cancelled {
        streamed: String,
        reasoning: Vec<ForwardedReasoning>,
    },
    Auth {
        error: AgentError,
        forwarded: bool,
        refused: Option<Box<RefusedProviderAccount>>,
    },
    /// The conversation moves to another provider's model before the request
    /// goes out again.
    Reroute {
        reroute: Box<Reroute>,
        forwarded: bool,
    },
    /// The user picked another model or level while the request waited, so it
    /// goes out again under those instead.
    SettingsChanged {
        forwarded: bool,
    },
    Other(AgentError),
}

impl From<AgentError> for StreamError {
    fn from(e: AgentError) -> Self {
        Self::Other(e)
    }
}

impl From<StreamError> for AgentError {
    fn from(e: StreamError) -> Self {
        match e {
            StreamError::Cancelled { .. } => Self::Cancelled,
            StreamError::Auth { error, .. } => error,
            StreamError::Reroute { reroute, .. } => Self::Rerouted(reroute),
            // Only a request sent with live settings stops for them, and its
            // agent applies them rather than converting the error.
            StreamError::SettingsChanged { .. } => Self::Cancelled,
            StreamError::Partial { error, .. } => error,
            StreamError::Other(e) => e,
        }
    }
}

/// Whether the request's provider stalls it, and since when it fails.
#[derive(Default)]
struct StallState {
    failing_since: Option<Instant>,
    told: bool,
}

/// Follows a request over all its attempts. Shared with the task that forwards an attempt's
/// output, which ends the stall.
#[derive(Clone, Default)]
struct StallWatch(Arc<Mutex<StallState>>);

impl StallWatch {
    fn state(&self) -> MutexGuard<'_, StallState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The stall to tell of once an attempt failed at `now` and the next waits `delay`.
    fn failed(
        &self,
        error: &AgentError,
        spent: Option<&ProviderAccountExhaustion>,
        model: &Model,
        now: Instant,
        delay: Duration,
    ) -> Option<ProviderStall> {
        let mut state = self.state();
        let failing_since = *state.failing_since.get_or_insert(now);
        let cause = match spent {
            Some(spent) if spent.until_ms.is_none_or(outlasts_a_hiccup) => StallCause::Spent,
            _ if now.duration_since(failing_since) + delay >= STALL_AFTER => StallCause::Failing,
            _ => return None,
        };
        (!mem::replace(&mut state.told, true)).then(|| ProviderStall {
            provider: model.provider_display_name(),
            model: model.spec(),
            cause,
            message: error.retry_message(),
            until_ms: spent
                .filter(|_| cause == StallCause::Spent)
                .and_then(|spent| spent.until_ms),
        })
    }

    fn over(&self, event_tx: Option<&EventSender>) {
        if mem::take(&mut *self.state()).told
            && let Some(event_tx) = event_tx
        {
            let _ = event_tx.send(AgentEvent::ProviderStall(None));
        }
    }
}

#[derive(Default)]
pub(crate) struct StreamRetry {
    state: RetryState,
    first_attempt_at: Option<Instant>,
    stall: StallWatch,
}

impl StreamRetry {
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn wait(
        &mut self,
        error: AgentError,
        spent: Option<&ProviderAccountExhaustion>,
        model: &Model,
        event_tx: Option<&EventSender>,
        cancel: &CancelToken,
        retry_now: &Nudge,
        live: Option<&LiveSwitch>,
    ) -> Result<(), AgentError> {
        if !error.is_retryable() {
            return Err(error);
        }
        let changed = live.map(LiveSwitch::listen);
        if live.is_some_and(LiveSwitch::is_pending) {
            return Ok(());
        }
        let first_attempt_at = *self.first_attempt_at.get_or_insert_with(Instant::now);
        let hint_ms = error
            .retry_after()
            .and_then(|after| u64::try_from(after.as_millis()).ok());
        let budget = if error.is_outage() {
            Budget::Unbounded
        } else {
            Budget::Attempts
        };
        let (attempt, delay, source) = match self.state.decide_within(error.retry_after(), budget) {
            RetryDecision::Wait {
                attempt,
                delay,
                source,
            } => (attempt, delay, source),
            RetryDecision::GiveUp(reason) => {
                warn!(
                    target: target::PROVIDER,
                    event = EVENT_RETRY_EXHAUSTED,
                    provider = %model.provider,
                    model = %model.id,
                    attempt = self.state.attempts(),
                    max_retries = MAX_RETRIES,
                    reason = reason.as_str(),
                    retry_after_ms = hint_ms,
                    status = error.status(),
                    error_kind = error.kind(),
                    elapsed_ms = first_attempt_at.elapsed().as_millis() as u64,
                    outcome = OUTCOME_ERROR,
                    "giving up after retrying"
                );
                return Err(error);
            }
        };
        let Some((deadline, delay_ms)) = retry_schedule(Instant::now(), delay) else {
            warn!(
                target: target::PROVIDER,
                event = EVENT_RETRY_EXHAUSTED,
                provider = %model.provider,
                model = %model.id,
                attempt,
                reason = UNREPRESENTABLE_RETRY_DELAY,
                delay_secs = delay.as_secs(),
                status = error.status(),
                error_kind = error.kind(),
                outcome = OUTCOME_ERROR,
                "provider retry delay cannot be scheduled"
            );
            return Err(error);
        };
        warn!(
            target: target::PROVIDER,
            event = EVENT_RETRY,
            provider = %model.provider,
            model = %model.id,
            attempt,
            max_retries = MAX_RETRIES,
            delay_ms,
            delay_source = source.as_str(),
            retry_after_ms = hint_ms,
            status = error.status(),
            error_kind = error.kind(),
            error = %error,
            "retryable, will retry"
        );
        let nudged = retry_now.listen();
        if let Some(event_tx) = event_tx {
            if let Some(stall) = self
                .stall
                .failed(&error, spent, model, Instant::now(), delay)
            {
                event_tx.send(AgentEvent::ProviderStall(Some(Box::new(stall))))?;
            }
            event_tx.send(AgentEvent::Retry {
                attempt,
                message: error.retry_message(),
                delay_ms,
            })?;
        }
        let waited = async {
            futures_lite::future::race(
                async {
                    Timer::at(deadline).await;
                },
                futures_lite::future::race(
                    async {
                        nudged.await;
                    },
                    async {
                        match changed {
                            Some(changed) => changed.await,
                            None => std::future::pending().await,
                        }
                    },
                ),
            )
            .await;
        };
        futures_lite::future::race(waited, cancel.cancelled()).await;
        if cancel.is_cancelled() {
            if let Some(event_tx) = event_tx {
                let _ = event_tx.send(AgentEvent::RequestWait { wait: None });
            }
            self.stall.over(event_tx);
            return Err(AgentError::Cancelled);
        }
        Ok(())
    }

    fn recovered(&mut self, model: &Model) {
        if self.state.attempts() > 0 {
            info!(
                target: target::PROVIDER,
                event = EVENT_RETRY_RECOVERED,
                provider = %model.provider,
                model = %model.id,
                attempt = self.state.attempts(),
                elapsed_ms = self.first_attempt_at.map_or(0, |started| started.elapsed().as_millis() as u64),
                outcome = OUTCOME_OK,
                "request succeeded after retrying"
            );
        }
        *self = Self::default();
    }

    pub(crate) fn reset(&mut self, event_tx: &EventSender) {
        self.stall.over(Some(event_tx));
        *self = Self::default();
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_with_retry(
    provider: &dyn Provider,
    model: &Model,
    messages: &[Message],
    system: &str,
    tools: &Value,
    event_tx: &EventSender,
    cancel: &CancelToken,
    retry_now: &Nudge,
    opts: RequestOptions,
    cache_key: Option<&CacheKey>,
    speculative: Option<&Arc<SpeculativeRuns>>,
    call_ids: CallIds,
    retry: &mut StreamRetry,
    live: Option<&LiveSwitch>,
    root: Option<&Path>,
) -> Result<StreamResponse, StreamError> {
    stream_with_retry_inner(
        provider,
        messages,
        model,
        system,
        tools,
        Some(event_tx),
        false,
        cancel,
        Some(retry_now),
        opts,
        cache_key,
        speculative,
        call_ids,
        retry,
        live,
        root,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_silent_with_retry(
    provider: &dyn Provider,
    model: &Model,
    messages: &[Message],
    system: &str,
    tools: &Value,
    progress_tx: Option<&EventSender>,
    cancel: &CancelToken,
    retry_now: Option<&Nudge>,
    opts: RequestOptions,
    cache_key: Option<&CacheKey>,
) -> Result<StreamResponse, StreamError> {
    stream_with_retry_inner(
        provider,
        messages,
        model,
        system,
        tools,
        progress_tx,
        true,
        cancel,
        retry_now,
        opts,
        cache_key,
        None,
        CallIds::default(),
        &mut StreamRetry::default(),
        None,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn stream_with_retry_inner(
    provider: &dyn Provider,
    messages: &[Message],
    model: &Model,
    system: &str,
    tools: &Value,
    event_tx: Option<&EventSender>,
    progress_only: bool,
    cancel: &CancelToken,
    retry_now: Option<&Nudge>,
    opts: RequestOptions,
    cache_key: Option<&CacheKey>,
    speculative: Option<&Arc<SpeculativeRuns>>,
    call_ids: CallIds,
    retry: &mut StreamRetry,
    live: Option<&LiveSwitch>,
    root: Option<&Path>,
) -> Result<StreamResponse, StreamError> {
    let stall = retry.stall.clone();
    let result = attempt_until_answered(
        provider,
        messages,
        model,
        system,
        tools,
        event_tx,
        progress_only,
        cancel,
        retry_now,
        opts,
        cache_key,
        speculative,
        call_ids,
        retry,
        live,
        root,
    )
    .await;
    stall.over(event_tx);
    result
}

#[allow(clippy::too_many_arguments)]
async fn attempt_until_answered(
    provider: &dyn Provider,
    messages: &[Message],
    model: &Model,
    system: &str,
    tools: &Value,
    event_tx: Option<&EventSender>,
    progress_only: bool,
    cancel: &CancelToken,
    retry_now: Option<&Nudge>,
    opts: RequestOptions,
    cache_key: Option<&CacheKey>,
    speculative: Option<&Arc<SpeculativeRuns>>,
    mut call_ids: CallIds,
    retry: &mut StreamRetry,
    live: Option<&LiveSwitch>,
    root: Option<&Path>,
) -> Result<StreamResponse, StreamError> {
    let opts = opts.clamped(model);
    if let Some(message) = provider.refuses(model, &opts) {
        return Err(AgentError::Config { message }.into());
    }
    let root: Option<Arc<Path>> = root.map(Arc::from);
    let messages = caudra_providers::adapt_attachments_for_model(model, messages);
    let messages = &*messages;
    retry.first_attempt_at.get_or_insert_with(Instant::now);
    // Only a request the user can send again says that it waits.
    let request = match event_tx.and(retry_now) {
        Some(_) => Some(SilentRequest::new(model, retry.stall.clone()).await),
        None => None,
    };
    let unheard = Nudge::default();
    let retry_now = retry_now.unwrap_or(&unheard);
    // How often each account refused since the last wait. The answer to another
    // request can reopen one that refuses this request each time.
    let mut refused_by = HashMap::new();
    loop {
        if let Some(runs) = speculative {
            runs.begin_attempt();
        }
        call_ids.begin_attempt();
        let started = Instant::now();
        let (ptx, prx) = flume::unbounded();
        let silent = request.as_ref().map(SilentRequest::sent);
        if let (Some(silent), Some(event_tx)) = (&silent, event_tx) {
            event_tx.send(silent.event())?;
        }
        let forwarder = smol::spawn({
            let event_tx = event_tx.cloned();
            let speculative = speculative.cloned();
            let root = root.clone();
            let silent = silent.clone();
            async move {
                forward_provider_events(
                    prx,
                    event_tx.as_ref(),
                    progress_only,
                    speculative,
                    call_ids,
                    root,
                    silent,
                )
                .await
            }
        });
        let answer = futures_lite::future::race(
            provider.stream_message(
                model,
                messages,
                system,
                tools,
                &ptx,
                opts.clone(),
                cache_key,
            ),
            async {
                cancel.cancelled().await;
                Err(AgentError::Cancelled)
            },
        );
        let result = futures_lite::future::race(async { Some(answer.await) }, async {
            match &silent {
                Some(silent) => silent.given_up(retry_now, live).await,
                None => std::future::pending().await,
            }
            None
        })
        .await;
        drop(ptx);
        let ForwardedStream {
            streamed,
            reasoning,
            forwarded,
            refused,
            call_ids: streamed_ids,
        } = forwarder.await;
        call_ids = streamed_ids;
        let Some(result) = result else {
            info!(
                target: target::PROVIDER,
                event = EVENT_REQUEST_FINISHED,
                provider = %model.provider,
                model = %model.id,
                attempt = retry.state.attempts() + 1,
                duration_ms = started.elapsed().as_millis() as u64,
                outcome = OUTCOME_GIVEN_UP,
                "the user gave up on a request without output"
            );
            if let Some(runs) = speculative {
                runs.abandon_unfinished();
            }
            if live.is_some_and(LiveSwitch::is_pending) {
                return Err(StreamError::SettingsChanged { forwarded });
            }
            if forwarded && let Some(event_tx) = event_tx {
                event_tx.send(AgentEvent::StreamReset)?;
            }
            continue;
        };
        match result {
            Ok(mut r) => {
                call_ids.rename(&mut r);
                canonicalize_tool_names(&mut r.message);
                let refused =
                    r.stop_reason == Some(StopReason::Refusal) && !r.message.has_tool_calls();
                // A refused reply asks for nothing, so what it started early stays unclaimed.
                if let Some(runs) = speculative.filter(|_| !refused) {
                    runs.reconcile(&mut r.message);
                    runs.finalize(&mut r);
                }
                let durations: Vec<_> = reasoning.iter().map(|run| run.duration).collect();
                attach_reasoning_durations(&mut r.message, &durations);
                r.message.reasoning_source = Some(ReasoningSource::sent(
                    model,
                    provider.reasoning_transport(model),
                    &opts.thinking,
                ));
                emit_api_request(model, &r, opts, started.elapsed());
                retry.recovered(model);
                return Ok(r);
            }
            Err(error) if opts.purpose == Some(LedgerPurpose::Incognito.storage_name()) => {
                return Err(error.into());
            }
            Err(AgentError::Rerouted(reroute)) => {
                return Err(StreamError::Reroute { reroute, forwarded });
            }
            Err(e) if speculative.is_some_and(|runs| runs.has_admitted()) => {
                if !matches!(e, AgentError::Cancelled) {
                    emit_api_error(model, &e, retry.state.attempts() + 1, started.elapsed());
                }
                let Some(runs) = speculative else {
                    return Err(e.into());
                };
                let mut message = runs.recover_partial();
                let mut content: Vec<_> =
                    reasoning
                        .into_iter()
                        .filter(|run| !run.text.is_empty())
                        .map(|run| ContentBlock::Thinking {
                            thinking: run.text,
                            signature: None,
                            duration_ms: Some(
                                run.duration.as_millis().min(u128::from(u64::MAX)) as u64
                            ),
                            interrupted: true,
                            responses: None,
                        })
                        .collect();
                if !streamed.is_empty() {
                    content.push(ContentBlock::Text { text: streamed });
                }
                content.append(&mut message.content);
                message.content = content;
                message.reasoning_source = Some(ReasoningSource::sent(
                    model,
                    provider.reasoning_transport(model),
                    &opts.thinking,
                ));
                return Err(StreamError::Partial {
                    response: Box::new(StreamResponse {
                        message,
                        stop_reason: Some(StopReason::ToolUse),
                        tool_name_aliases: runs.aliases(),
                        ..StreamResponse::default()
                    }),
                    error: e,
                });
            }
            Err(AgentError::Cancelled) => {
                info!(
                    target: target::PROVIDER,
                    event = EVENT_REQUEST_FINISHED,
                    provider = %model.provider,
                    model = %model.id,
                    attempt = retry.state.attempts() + 1,
                    duration_ms = started.elapsed().as_millis() as u64,
                    outcome = OUTCOME_CANCELLED,
                    "request cancelled"
                );
                return Err(StreamError::Cancelled {
                    streamed,
                    reasoning,
                });
            }
            Err(e) => {
                emit_api_error(model, &e, retry.state.attempts() + 1, started.elapsed());
                let failover = match &refused {
                    Some(account) => {
                        provider
                            .failover(RefusedRequest {
                                account: &account.name,
                                error: &e,
                                model_id: &model.id,
                                opts: &opts,
                                cache_key,
                            })
                            .await
                    }
                    None => Failover::STAY,
                };
                let (switched, spent) = match failover {
                    Failover::Reroute(reroute) => {
                        if let Some(runs) = speculative {
                            runs.abandon_unfinished();
                        }
                        return Err(StreamError::Reroute { reroute, forwarded });
                    }
                    Failover::Switched => {
                        let account = refused.as_ref().map(|account| account.name.clone());
                        let refusals = refused_by.entry(account).or_insert(0);
                        *refusals += 1;
                        (*refusals <= REFUSALS_BEFORE_A_WAIT, None)
                    }
                    Failover::Stay { exhausted } => {
                        if let (Some(exhaustion), Some(tx)) = (&exhausted, event_tx) {
                            let _ = tx.send(AgentEvent::ProviderAccountExhausted(Box::new(
                                exhaustion.clone(),
                            )));
                        }
                        (false, exhausted)
                    }
                };
                if switched || e.is_retryable() {
                    // The attempt's children outlive their ids: the message they
                    // were dispatched for is gone, so whatever they went on to
                    // report would name a row the retry will never draw. What
                    // already answered is kept, and the retried message either
                    // claims it or reports it.
                    if let Some(runs) = speculative {
                        runs.abandon_unfinished();
                    }
                    if switched {
                        if forwarded && let Some(event_tx) = event_tx {
                            event_tx.send(AgentEvent::StreamReset)?;
                        }
                        continue;
                    }
                    retry
                        .wait(e, spent.as_ref(), model, event_tx, cancel, retry_now, live)
                        .await
                        .map_err(|error| match error {
                            AgentError::Cancelled => StreamError::Cancelled {
                                streamed: String::new(),
                                reasoning: Vec::new(),
                            },
                            error => StreamError::Other(error),
                        })?;
                    if live.is_some_and(LiveSwitch::is_pending) {
                        return Err(StreamError::SettingsChanged { forwarded });
                    }
                    refused_by.clear();
                    continue;
                }
                // The status is reported but never the body: see
                // `error_description`.
                warn!(
                    target: target::PROVIDER,
                    event = EVENT_REQUEST_FAILED,
                    provider = %model.provider,
                    model = %model.id,
                    attempt = retry.state.attempts() + 1,
                    status = e.status(),
                    error_kind = e.kind(),
                    auth = e.is_auth_error(),
                    duration_ms = started.elapsed().as_millis() as u64,
                    outcome = OUTCOME_ERROR,
                    "request failed without a retry"
                );
                if e.is_auth_error() {
                    return Err(StreamError::Auth {
                        error: e,
                        forwarded,
                        refused,
                    });
                }
                return Err(e.into());
            }
        }
    }
}

fn retry_schedule(now: Instant, delay: Duration) -> Option<(Instant, u64)> {
    let delay_ms = u64::try_from(delay.as_millis()).ok()?;
    Some((now.checked_add(delay)?, delay_ms))
}

/// No telemetry gate: the event feeds the log file through the same call, and
/// the telemetry layer no-ops when telemetry is off.
fn emit_api_request(model: &Model, r: &StreamResponse, opts: RequestOptions, took: Duration) {
    if opts.purpose == Some(LedgerPurpose::Incognito.storage_name()) {
        return;
    }
    let usage = &r.usage;
    // A subscription's rates describe a bill that never arrives, so the spend
    // metric must not see them.
    let (cost, subscription) = match r.billing(model) {
        Billing::Api => (model.billed_cost(usage, opts.fast), None),
        Billing::Subscription => (None, model.billed_cost(usage, opts.fast)),
    };
    caudra_otel::emit::api_request(&caudra_otel::emit::ApiRequest {
        model: &model.id,
        provider: &model.provider,
        input_tokens: usage.input,
        output_tokens: usage.output,
        cache_read_tokens: usage.cache_read,
        cache_creation_tokens: usage.cache_creation,
        cost_usd: cost.unwrap_or(0.0),
        subscription_cost_usd: subscription.unwrap_or(0.0),
        duration: took,
        stop_reason: r.stop_reason.map(<&'static str>::from),
    });
}

fn emit_api_error(model: &Model, error: &AgentError, attempt: u32, took: Duration) {
    caudra_otel::emit::api_error(&caudra_otel::emit::ApiError {
        model: &model.id,
        provider: &model.provider,
        error: &error_description(error),
        status_code: match error {
            AgentError::Api { status, .. } => Some(*status),
            _ => None,
        },
        attempt,
        duration: took,
    });
}

/// A provider's error body is often echoed request content (quoted message
/// text, masked keys, whatever a gateway returns), so only the status is
/// reported. Every other variant is generated locally.
fn error_description(error: &AgentError) -> String {
    match error {
        AgentError::Api { status, .. } => format!("API error ({status})"),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use crate::Envelope;
    use crate::agent::live_switch::SettingsChange;
    use crate::agent::tool_dispatch::{ResponseObservations, ToolOutcome};
    use crate::tools::{ToolLive, ToolSource};
    use crate::types::TodoStatus;
    use caudra_config::spaces::SpaceContext;
    use caudra_providers::Role;
    use caudra_providers::provider::BoxFuture;
    use caudra_providers::provider_accounts::SelectionMode;
    use caudra_providers::{
        InvalidToolInput, ModelInfo, OutputControls, ThinkingConfig, invalid_tool_input,
    };
    use futures_lite::future::poll_once;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::future::pending;
    use std::pin::pin;
    use std::sync::atomic::AtomicUsize;
    use test_case::test_case;

    use super::*;

    const SECRET_BODY: &str = "messages.0.content: \"my private prompt\", key sk-abc";
    const TOOL_ID: &str = "toolu_1";
    const INCOMPLETE_ID: &str = "toolu_incomplete";
    const WIRE_READ: &str = "wire_read";
    const LIVE_ANNOTATION: &str = "building graph";
    const TRANSPORT_FAILURE: &str = "stream interrupted";
    const MALFORMED_COMMAND: &str = r#"{"command":"echo safe""#;
    const COMMAND: &str = "echo safe";
    const PARTIAL_REASONING: &str = "Inspect the file first.";
    const PARTIAL_TEXT: &str = "Reading the file.";
    const EARLY_INPUT: &str = r#"{"path":"early"}"#;
    const LATE_INPUT: &str = r#"{"path":"late"}"#;
    const EARLY_FAILURE: &str = "earlier call failed";
    const QUOTA_RESET: Duration = Duration::from_secs(13 * 3_600);
    const WEEKLY_RESET: Duration = Duration::from_secs(7 * 24 * 3_600);
    const RETRY_STATUS: u16 = 500;
    const FIRST_ACCOUNT: &str = "personal";
    const SECOND_ACCOUNT: &str = "team";
    const RETRY_MODEL: &str = "anthropic/claude-sonnet-4-20250514";
    const PREFILLED: u32 = 100;
    const PROMPT: u32 = 1_000;
    const ANSWER: &str = "answer";
    const PREFILL_RUN: u64 = 1;
    const RESETS_AT_MS: u64 = 4_000_000_000_000;

    struct RetryProvider {
        calls: AtomicUsize,
        failures: usize,
        delay: Duration,
    }

    impl RetryProvider {
        fn error(&self) -> AgentError {
            AgentError::Api {
                status: RETRY_STATUS,
                message: TRANSPORT_FAILURE.into(),
                retry_after: Some(self.delay),
            }
        }
    }

    impl Provider for RetryProvider {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            _: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                if self.calls.fetch_add(1, Ordering::SeqCst) < self.failures {
                    Err(self.error())
                } else {
                    Ok(StreamResponse::default())
                }
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[test_case(false ; "shared_exhaustion")]
    #[test_case(true ; "successful_response_resets")]
    fn continuation_and_stream_share_retry_budget(recover: bool) {
        smol::block_on(async {
            let provider = RetryProvider {
                calls: AtomicUsize::new(0),
                failures: if recover { 1 } else { usize::MAX },
                delay: Duration::ZERO,
            };
            let model = Model::from_spec(RETRY_MODEL).unwrap();
            let (events, rx) = flume::unbounded();
            let sender = EventSender::new(events, 0);
            let cancel = CancelToken::none();
            let nudge = Nudge::default();
            let mut retry = StreamRetry::default();
            retry
                .wait(
                    provider.error(),
                    None,
                    &model,
                    Some(&sender),
                    &cancel,
                    &nudge,
                    None,
                )
                .await
                .unwrap();
            let first_attempt_at = retry.first_attempt_at;
            let result = stream_with_retry(
                &provider,
                &model,
                &[],
                "",
                &json!([]),
                &sender,
                &cancel,
                &nudge,
                RequestOptions::default(),
                None,
                None,
                CallIds::default(),
                &mut retry,
                None,
                None,
            )
            .await;
            let expected_attempts = if recover { 2 } else { MAX_RETRIES };
            let attempts: Vec<_> = rx
                .drain()
                .filter_map(|envelope| match envelope.event {
                    AgentEvent::Retry { attempt, .. } => Some(attempt),
                    _ => None,
                })
                .collect();
            assert_eq!(attempts, (1..=expected_attempts).collect::<Vec<_>>());
            assert_eq!(
                provider.calls.load(Ordering::SeqCst),
                expected_attempts as usize
            );
            if recover {
                assert!(result.is_ok());
                assert_eq!(retry.state.attempts(), 0);
                assert_eq!(retry.first_attempt_at, None);
                retry
                    .wait(provider.error(), None, &model, None, &cancel, &nudge, None)
                    .await
                    .unwrap();
                assert_eq!(retry.state.attempts(), 1);
            } else {
                assert!(matches!(result, Err(StreamError::Other(AgentError::Api {
                    status: RETRY_STATUS,
                    message,
                    retry_after: Some(Duration::ZERO),
                })) if message == TRANSPORT_FAILURE));
                assert_eq!(retry.state.attempts(), MAX_RETRIES);
                assert_eq!(retry.first_attempt_at, first_attempt_at);
                let error = retry
                    .wait(
                        provider.error(),
                        None,
                        &model,
                        Some(&sender),
                        &cancel,
                        &nudge,
                        None,
                    )
                    .await
                    .unwrap_err();
                assert_eq!(error.to_string(), provider.error().to_string());
                assert!(rx.is_empty());
            }
        });
    }

    #[test]
    fn a_control_the_provider_lacks_stops_the_request_before_it_is_sent() {
        let provider = RetryProvider {
            calls: AtomicUsize::new(0),
            failures: 0,
            delay: Duration::ZERO,
        };
        let model = Model::from_spec(RETRY_MODEL).unwrap();
        let opts = RequestOptions {
            output: Some(Arc::new(OutputControls {
                seed: Some(PREFILL_RUN),
                ..OutputControls::default()
            })),
            ..RequestOptions::default()
        };
        let refusal = provider.refuses(&model, &opts).unwrap();

        let error = smol::block_on(stream_silent_with_retry(
            &provider,
            &model,
            &[],
            "",
            &json!([]),
            None,
            &CancelToken::none(),
            None,
            opts,
            None,
        ))
        .unwrap_err();

        assert!(matches!(
            error,
            StreamError::Other(AgentError::Config { message }) if message == refusal
        ));
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    }

    /// What the provider streams for one request, and how the request ends.
    type ScriptedAnswer = (Vec<ProviderEvent>, Result<(), AgentError>);

    /// Answers a request with what it holds of its script, oldest first, and leaves any later
    /// request without output.
    struct ScriptedProvider(Mutex<VecDeque<ScriptedAnswer>>);

    impl Provider for ScriptedProvider {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            events: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                let next = self.0.lock().unwrap().pop_front();
                let Some((script, result)) = next else {
                    return std::future::pending().await;
                };
                for event in script {
                    events.send(event).unwrap();
                }
                result.map(|()| StreamResponse::default())
            })
        }

        fn failover<'a>(&'a self, request: RefusedRequest<'a>) -> BoxFuture<'a, Failover> {
            Box::pin(async move {
                if request.account == spent().provider_account {
                    Failover::Stay {
                        exhausted: Some(spent()),
                    }
                } else {
                    Failover::Switched
                }
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    fn overloaded() -> Result<(), AgentError> {
        Err(AgentError::Api {
            status: RETRY_STATUS,
            message: TRANSPORT_FAILURE.into(),
            retry_after: Some(Duration::ZERO),
        })
    }

    fn head() -> ProviderEvent {
        ProviderEvent::ResponseHead
    }

    fn text() -> ProviderEvent {
        ProviderEvent::TextDelta {
            text: ANSWER.into(),
        }
    }

    fn progress() -> ProviderEvent {
        ProviderEvent::PromptProgress {
            processed: 1,
            total: 2,
            cache: 0,
        }
    }

    #[test_case(vec![(vec![head(), text()], Ok(()))], &["sent", "accepted", "over", "text"] ; "output_ends_the_wait")]
    #[test_case(vec![(vec![text(), text()], Ok(()))], &["sent", "over", "text", "text"] ; "output_before_any_head")]
    #[test_case(vec![(vec![head(), head()], Ok(()))], &["sent", "accepted", "over"] ; "a_head_sent_again_tells_nothing")]
    #[test_case(
        vec![(vec![head(), progress(), text()], Ok(()))],
        &["sent", "accepted", "progress", "progress", "over", "text"];
        "reading_the_prompt_is_no_output"
    )]
    #[test_case(
        vec![(vec![ProviderEvent::ThinkingProgress { estimated_tokens: None }], Ok(()))],
        &["sent", "over", "thinking"];
        "hidden_reasoning_is_output"
    )]
    #[test_case(
        vec![(Vec::new(), overloaded()), (vec![head(), text()], Ok(()))],
        &["sent", "over", "retry", "sent", "accepted", "over", "text"];
        "each_attempt_waits_anew"
    )]
    fn a_request_tells_where_it_stands_until_output_comes(
        script: Vec<(Vec<ProviderEvent>, Result<(), AgentError>)>,
        expected: &[&str],
    ) {
        let provider = ScriptedProvider(Mutex::new(script.into()));
        let model = Model::from_spec(RETRY_MODEL).unwrap();
        let (events, rx) = flume::unbounded();
        let result = smol::block_on(stream_with_retry(
            &provider,
            &model,
            &[],
            "",
            &json!([]),
            &EventSender::new(events, 0),
            &CancelToken::none(),
            &Nudge::default(),
            RequestOptions::default(),
            None,
            None,
            CallIds::default(),
            &mut StreamRetry::default(),
            None,
            None,
        ));

        assert!(result.is_ok());
        let told: Vec<_> = rx
            .drain()
            .map(|envelope| match envelope.event {
                AgentEvent::RequestWait { wait: Some(wait) } => {
                    assert_eq!(wait.provider, model.provider_display_name());
                    assert_eq!(wait.model, model.id);
                    assert_eq!(wait.slow_after_ms, millis(SLOW_WITHOUT_HISTORY));
                    if wait.accepted { "accepted" } else { "sent" }
                }
                AgentEvent::RequestWait { wait: None } => "over",
                AgentEvent::Retry { .. } => "retry",
                AgentEvent::PromptProgress { .. } => "progress",
                AgentEvent::ThinkingProgress { .. } => "thinking",
                AgentEvent::TextDelta { .. } => "text",
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(told, expected);
    }

    const AT_ONCE: Duration = Duration::ZERO;

    fn silent_request(slow_after: Duration, answered: bool) -> SilentRequest {
        SilentRequest {
            wait: RequestWait {
                provider: String::new(),
                model: String::new(),
                accepted: true,
                elapsed_ms: 0,
                slow_after_ms: millis(slow_after),
            },
            sent_at: Instant::now(),
            answered: Arc::new(AtomicBool::new(answered)),
            stall: StallWatch::default(),
        }
    }

    fn other_model() -> SettingsChange {
        SettingsChange::model(
            Arc::new(ScriptedProvider(Mutex::default())),
            Model::from_spec(RETRY_MODEL).unwrap(),
        )
    }

    #[test_case(AT_ONCE, false, |nudge, _| nudge.notify() => true ; "sent_again_once_slow")]
    #[test_case(SLOW_WITHOUT_HISTORY, false, |nudge, _| nudge.notify() => false ; "sent_again_too_soon")]
    #[test_case(AT_ONCE, true, |nudge, _| nudge.notify() => false ; "sent_again_after_output")]
    #[test_case(SLOW_WITHOUT_HISTORY, false, |_, live| live.request(other_model()) => true ; "another_model")]
    #[test_case(SLOW_WITHOUT_HISTORY, true, |_, live| live.request(other_model()) => false ; "another_model_after_output")]
    #[test_case(AT_ONCE, false, |_, live| live.request(SettingsChange::thinking(ThinkingConfig::Off)) => false ; "another_level")]
    fn the_user_gives_up_on_a_request(
        slow_after: Duration,
        answered: bool,
        act: fn(&Nudge, &LiveSwitch),
    ) -> bool {
        let request = silent_request(slow_after, answered);
        let (nudge, live) = (Nudge::default(), LiveSwitch::default());
        smol::block_on(async {
            let mut given_up = pin!(request.given_up(&nudge, Some(&live)));
            assert!(poll_once(&mut given_up).await.is_none());
            act(&nudge, &live);
            poll_once(&mut given_up).await.is_some()
        })
    }

    #[test]
    fn a_request_is_told_again_once_it_got_slow() {
        let (events, rx) = flume::unbounded();
        let sender = EventSender::new(events, 0);
        let (provider_events, prx) = flume::unbounded();
        let forwarding = forward_provider_events(
            prx,
            Some(&sender),
            false,
            None,
            CallIds::default(),
            None,
            Some(silent_request(AT_ONCE, false)),
        );
        smol::block_on(futures_lite::future::zip(forwarding, async {
            let told = rx.recv_async().await.unwrap().event;
            assert!(matches!(
                told,
                AgentEvent::RequestWait { wait: Some(wait) } if wait.elapsed_ms >= wait.slow_after_ms
            ));
            drop(provider_events);
        }));
        assert!(matches!(
            rx.drain()
                .map(|envelope| envelope.event)
                .collect::<Vec<_>>()[..],
            [AgentEvent::RequestWait { wait: None }]
        ));
    }

    #[test]
    fn a_model_pick_ends_a_request_without_output() {
        let (events, rx) = flume::unbounded();
        let sender = EventSender::new(events, 0);
        let live = LiveSwitch::default();
        let (nudge, cancel) = (Nudge::default(), CancelToken::none());
        let provider = ScriptedProvider(Mutex::default());
        let model = Model::from_spec(RETRY_MODEL).unwrap();
        let mut retry = StreamRetry::default();
        let tools = json!([]);
        let request = stream_with_retry(
            &provider,
            &model,
            &[],
            "",
            &tools,
            &sender,
            &cancel,
            &nudge,
            RequestOptions::default(),
            None,
            None,
            CallIds::default(),
            &mut retry,
            Some(&live),
            None,
        );
        let (result, ()) = smol::block_on(futures_lite::future::zip(request, async {
            let sent = rx.recv_async().await.unwrap().event;
            assert!(matches!(sent, AgentEvent::RequestWait { wait: Some(_) }));
            live.request(other_model());
        }));

        assert!(matches!(
            result,
            Err(StreamError::SettingsChanged { forwarded: false })
        ));
        assert!(live.is_pending());
        assert!(matches!(
            rx.recv().unwrap().event,
            AgentEvent::RequestWait { wait: None }
        ));
    }

    fn told_stalls(events: &flume::Receiver<Envelope>) -> Vec<Option<StallCause>> {
        events
            .drain()
            .filter_map(|envelope| match envelope.event {
                AgentEvent::ProviderStall(stall) => Some(stall.map(|stall| stall.cause)),
                _ => None,
            })
            .collect()
    }

    fn spent() -> ProviderAccountExhaustion {
        ProviderAccountExhaustion {
            provider: "anthropic".into(),
            provider_account: "work".into(),
            mode: SelectionMode::Auto,
            until_ms: Some(RESETS_AT_MS),
            alternatives: Vec::new(),
        }
    }

    fn refused(name: String) -> ScriptedAnswer {
        let account = RefusedProviderAccount {
            provider: spent().provider,
            name,
            hub_name: None,
            renewable: true,
        };
        (
            vec![ProviderEvent::ProviderAccountRefused(Box::new(account))],
            overloaded(),
        )
    }

    #[test_case(&[FIRST_ACCOUNT, SECOND_ACCOUNT] => 0 ; "each_account_once")]
    #[test_case(&[FIRST_ACCOUNT, SECOND_ACCOUNT, FIRST_ACCOUNT] => 0 ; "an_account_again_once_it_opened")]
    #[test_case(&[FIRST_ACCOUNT, SECOND_ACCOUNT, FIRST_ACCOUNT, SECOND_ACCOUNT, FIRST_ACCOUNT] => 1 ; "an_account_three_times")]
    #[test_case(&[FIRST_ACCOUNT; 5] => 1 ; "an_account_again_after_the_wait")]
    fn a_request_that_goes_in_circles_waits(accounts: &[&str]) -> usize {
        let refusals = accounts.iter().map(|account| refused((*account).into()));
        let script = refusals.chain([(vec![], Ok(()))]).collect();
        let (events, rx) = flume::unbounded();
        smol::block_on(stream_silent_with_retry(
            &ScriptedProvider(Mutex::new(script)),
            &Model::from_spec(RETRY_MODEL).unwrap(),
            &[],
            "",
            &json!([]),
            Some(&EventSender::new(events, 0)),
            &CancelToken::none(),
            None,
            RequestOptions::default(),
            None,
        ))
        .unwrap();
        rx.drain()
            .filter(|message| matches!(message.event, AgentEvent::Retry { .. }))
            .count()
    }

    #[test]
    fn only_a_switch_skips_the_retry_wait() {
        let script = [
            refused(FIRST_ACCOUNT.into()),
            refused(spent().provider_account),
            (vec![], Ok(())),
        ];
        let provider = ScriptedProvider(Mutex::new(script.into()));
        let (events, rx) = flume::unbounded();
        smol::block_on(stream_silent_with_retry(
            &provider,
            &Model::from_spec(RETRY_MODEL).unwrap(),
            &[],
            "",
            &json!([]),
            Some(&EventSender::new(events, 0)),
            &CancelToken::none(),
            None,
            RequestOptions::default(),
            None,
        ))
        .unwrap();

        let events: Vec<_> = rx.drain().map(|message| message.event).collect();
        assert!(matches!(events.as_slice(), [
            AgentEvent::ProviderAccountExhausted(account),
            AgentEvent::ProviderStall(Some(stall)),
            AgentEvent::Retry { attempt: 1, delay_ms: 0, .. },
            AgentEvent::ProviderStall(None),
        ] if **account == spent() && stall.cause == StallCause::Spent && stall.until_ms == Some(RESETS_AT_MS)));
    }

    #[test_case(Duration::ZERO, STALL_AFTER => vec![false, true, false] ; "after_failing_for_long")]
    #[test_case(STALL_AFTER, Duration::ZERO => vec![true, false, false] ; "a_long_wait_counts_at_once")]
    #[test_case(Duration::ZERO, STALL_AFTER / 4 => vec![false, false, false] ; "a_hiccup_does_not")]
    fn a_failing_provider_is_told_once_it_stalls(delay: Duration, apart: Duration) -> Vec<bool> {
        let model = Model::from_spec(RETRY_MODEL).unwrap();
        let error = overloaded().unwrap_err();
        let (watch, start) = (StallWatch::default(), Instant::now());
        (0..3)
            .map(|attempt| {
                let stall = watch.failed(&error, None, &model, start + apart * attempt, delay);
                assert!(stall.as_ref().is_none_or(|stall| {
                    stall.cause == StallCause::Failing && stall.until_ms.is_none()
                }));
                stall.is_some()
            })
            .collect()
    }

    #[test]
    fn a_spent_provider_is_told_at_once_and_again_only_after_it_answered() {
        let model = Model::from_spec(RETRY_MODEL).unwrap();
        let error = overloaded().unwrap_err();
        let watch = StallWatch::default();
        let failed = || watch.failed(&error, Some(&spent()), &model, Instant::now(), AT_ONCE);

        let stall = failed().unwrap();
        assert_eq!(stall.cause, StallCause::Spent);
        assert_eq!(stall.until_ms, Some(RESETS_AT_MS));
        assert_eq!(stall.provider, model.provider_display_name());
        assert_eq!(failed(), None);
        watch.over(None);
        assert!(failed().is_some());
    }

    #[derive(Clone, Copy)]
    enum StallEnd {
        Output,
        Error,
        Cancel,
        Settings,
    }

    #[test_case(StallEnd::Output ; "output")]
    #[test_case(StallEnd::Error ; "error")]
    #[test_case(StallEnd::Cancel ; "cancel")]
    #[test_case(StallEnd::Settings ; "settings")]
    fn a_stall_is_over_however_its_request_ends(end: StallEnd) {
        let model = Model::from_spec(RETRY_MODEL).unwrap();
        let (events, rx) = flume::unbounded();
        let sender = EventSender::new(events, 0);
        let (live, nudge) = (LiveSwitch::default(), Nudge::default());
        let (trigger, cancel) = CancelToken::new();
        let quota = AgentError::Api {
            status: RETRY_STATUS,
            message: TRANSPORT_FAILURE.into(),
            retry_after: Some(QUOTA_RESET),
        };
        let last = match end {
            StallEnd::Error => (
                Vec::new(),
                Err(AgentError::Config {
                    message: TRANSPORT_FAILURE.into(),
                }),
            ),
            _ => (vec![head(), text()], Ok(())),
        };
        let provider = ScriptedProvider(Mutex::new(
            vec![(Vec::new(), Err(quota)), (Vec::new(), overloaded()), last].into(),
        ));
        let mut retry = StreamRetry::default();
        let tools = json!([]);
        let request = stream_with_retry(
            &provider,
            &model,
            &[],
            "",
            &tools,
            &sender,
            &cancel,
            &nudge,
            RequestOptions::default(),
            None,
            None,
            CallIds::default(),
            &mut retry,
            Some(&live),
            None,
        );
        let _ = smol::block_on(futures_lite::future::zip(request, async {
            loop {
                if let AgentEvent::ProviderStall(stall) = rx.recv_async().await.unwrap().event {
                    assert_eq!(stall.unwrap().cause, StallCause::Failing);
                    break;
                }
            }
            match end {
                StallEnd::Output | StallEnd::Error => nudge.notify(),
                StallEnd::Cancel => trigger.cancel(),
                StallEnd::Settings => {
                    live.request(other_model());
                }
            }
        }));

        assert_eq!(told_stalls(&rx), [None]);
    }

    #[test_case(false ; "nudge")]
    #[test_case(true ; "cancellation")]
    fn shared_retry_wait_preserves_hint_and_can_be_interrupted(cancelled: bool) {
        smol::block_on(async {
            let provider = RetryProvider {
                calls: AtomicUsize::new(0),
                failures: usize::MAX,
                delay: QUOTA_RESET,
            };
            let model = Model::from_spec(RETRY_MODEL).unwrap();
            let (events, rx) = flume::unbounded();
            let sender = EventSender::new(events, 0);
            let (trigger, cancel) = CancelToken::new();
            let mut trigger = Some(trigger);
            let nudge = Nudge::default();
            let mut retry = StreamRetry::default();
            let wait = retry.wait(
                provider.error(),
                None,
                &model,
                Some(&sender),
                &cancel,
                &nudge,
                None,
            );
            let (result, ()) = futures_lite::future::zip(wait, async {
                let stalled = rx.recv_async().await.unwrap();
                assert!(matches!(stalled.event, AgentEvent::ProviderStall(Some(_))));
                let envelope = rx.recv_async().await.unwrap();
                assert!(matches!(envelope.event, AgentEvent::Retry {
                    attempt: 1,
                    delay_ms,
                    ..
                } if u128::from(delay_ms) == QUOTA_RESET.as_millis()));
                if cancelled {
                    trigger.take().unwrap().cancel();
                } else {
                    nudge.notify();
                }
            })
            .await;
            let over = rx
                .drain()
                .any(|envelope| matches!(envelope.event, AgentEvent::RequestWait { wait: None }));
            assert_eq!(over, cancelled);
            if cancelled {
                assert!(matches!(result, Err(AgentError::Cancelled)));
            } else {
                assert!(result.is_ok());
            }
            assert_eq!(retry.state.attempts(), 1);
        });
    }

    #[test]
    fn incognito_does_not_resend_after_a_provider_error() {
        let provider = RetryProvider {
            calls: AtomicUsize::new(0),
            failures: 1,
            delay: Duration::ZERO,
        };
        let result = smol::block_on(stream_silent_with_retry(
            &provider,
            &Model::from_spec(RETRY_MODEL).unwrap(),
            &[],
            "",
            &json!([]),
            None,
            &CancelToken::none(),
            None,
            RequestOptions::for_purpose(
                LedgerPurpose::Incognito.storage_name(),
                &SpaceContext::detached(),
            ),
            None,
        ));
        assert!(result.is_err());
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn stream_retry_cancellation_preserves_empty_stream_error() {
        smol::block_on(async {
            let provider = RetryProvider {
                calls: AtomicUsize::new(0),
                failures: usize::MAX,
                delay: QUOTA_RESET,
            };
            let model = Model::from_spec(RETRY_MODEL).unwrap();
            let (events, rx) = flume::unbounded();
            let sender = EventSender::new(events, 0);
            let (trigger, cancel) = CancelToken::new();
            let nudge = Nudge::default();
            let tools = json!([]);
            let mut retry = StreamRetry::default();
            let request = stream_with_retry(
                &provider,
                &model,
                &[],
                "",
                &tools,
                &sender,
                &cancel,
                &nudge,
                RequestOptions::default(),
                None,
                None,
                CallIds::default(),
                &mut retry,
                None,
                None,
            );
            let (result, ()) = futures_lite::future::zip(request, async {
                loop {
                    if matches!(
                        rx.recv_async().await.unwrap().event,
                        AgentEvent::Retry { .. }
                    ) {
                        trigger.cancel();
                        break;
                    }
                }
            })
            .await;
            assert!(
                matches!(result, Err(StreamError::Cancelled { streamed, reasoning })
                if streamed.is_empty() && reasoning.is_empty())
            );
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
            assert_eq!(retry.state.attempts(), 1);
        });
    }

    #[test_case(Duration::ZERO ; "immediate")]
    #[test_case(QUOTA_RESET ; "subscription_quota_reset")]
    #[test_case(WEEKLY_RESET ; "weekly_quota_reset")]
    fn retry_schedule_preserves_the_full_delay(delay: Duration) {
        let now = Instant::now();
        let (deadline, delay_ms) = retry_schedule(now, delay).unwrap();
        assert_eq!(deadline.duration_since(now), delay);
        assert_eq!(u128::from(delay_ms), delay.as_millis());
    }

    #[test_case(Duration::MAX ; "duration_maximum")]
    #[test_case(Duration::from_millis(u64::MAX) + Duration::from_millis(1) ; "millisecond_overflow")]
    fn retry_schedule_rejects_unrepresentable_delays(delay: Duration) {
        assert_eq!(retry_schedule(Instant::now(), delay), None);
    }

    #[test_case(1 ; "bounded_source_prefix")]
    #[test_case(2 ; "distinct_source_slots")]
    fn independent_start_executes_before_tail_without_reordering_observations(limit: usize) {
        smol::block_on(async {
            let mut ctx = crate::tools::test_support::stub_ctx(&crate::AgentMode::Build);
            let observations = ResponseObservations::new(limit);
            ctx.steering_observations = Some(observations.clone());
            let (executed, effects) = flume::unbounded();
            ctx.local_tools = Arc::new(HashMap::from([(
                READ.into(),
                crate::tools::local_tool(move |input, ctx| {
                    let executed = executed.clone();
                    Box::pin(async move {
                        let earlier = ctx.tool_use_id.as_deref() == Some(INCOMPLETE_ID);
                        executed.send((ctx.steering_order, input)).unwrap();
                        if earlier {
                            Err(EARLY_FAILURE.into())
                        } else {
                            Ok(String::new())
                        }
                    })
                }),
            )]));
            let runs = Arc::new(SpeculativeRuns::new(&ctx, None));
            let (tx, rx) = flume::unbounded();
            let forwarding = smol::spawn({
                let runs = Arc::clone(&runs);
                async move {
                    forward_provider_events(
                        rx,
                        None,
                        false,
                        Some(runs),
                        CallIds::default(),
                        None,
                        None,
                    )
                    .await
                }
            });
            tx.send(ProviderEvent::ToolUseStart {
                id: TOOL_ID.into(),
                name: READ.into(),
                source_ordinal: Some(1),
            })
            .unwrap();
            tx.send(ProviderEvent::ToolInputDelta {
                id: TOOL_ID.into(),
                delta: LATE_INPUT.into(),
            })
            .unwrap();
            let later: Value = serde_json::from_str(LATE_INPUT).unwrap();
            assert_eq!(
                effects.recv_async().await.unwrap(),
                (vec![1], later.clone())
            );
            tx.send(ProviderEvent::TextDelta {
                text: PARTIAL_TEXT.into(),
            })
            .unwrap();
            tx.send(ProviderEvent::ToolUseStart {
                id: INCOMPLETE_ID.into(),
                name: READ.into(),
                source_ordinal: Some(0),
            })
            .unwrap();
            for fragment in ["{", &EARLY_INPUT[1..]] {
                tx.send(ProviderEvent::ToolInputDelta {
                    id: INCOMPLETE_ID.into(),
                    delta: fragment.into(),
                })
                .unwrap();
            }
            let earlier: Value = serde_json::from_str(EARLY_INPUT).unwrap();
            assert_eq!(
                effects.recv_async().await.unwrap(),
                (vec![0], earlier.clone())
            );
            for (id, input) in [(INCOMPLETE_ID, &earlier), (TOOL_ID, &later)] {
                tx.send(ProviderEvent::ToolInputReady {
                    id: id.into(),
                    name: READ.into(),
                    input: input.clone(),
                    invalid_input: None,
                })
                .unwrap();
            }
            drop(tx);
            forwarding.await;
            let mut response = StreamResponse {
                message: Message {
                    content: vec![
                        ContentBlock::tool_use(INCOMPLETE_ID, READ, earlier.clone()),
                        ContentBlock::tool_use(TOOL_ID, READ, later.clone()),
                    ],
                    ..Message::default()
                },
                ..StreamResponse::default()
            };
            runs.finalize(&mut response);
            runs.settled().await;
            assert!(effects.is_empty());
            assert_eq!(
                runs.partial_message()
                    .tool_uses()
                    .map(|(id, _, _)| id)
                    .collect::<Vec<_>>(),
                [INCOMPLETE_ID, TOOL_ID]
            );
            let first = runs
                .claim(INCOMPLETE_ID, READ, &earlier)
                .unwrap()
                .finish()
                .await;
            assert!(first.is_error);
            assert_eq!(first.output.as_text(), EARLY_FAILURE);
            assert!(
                !runs
                    .claim(TOOL_ID, READ, &later)
                    .unwrap()
                    .finish()
                    .await
                    .is_error
            );
            let (facts, _) = observations.take();
            assert_eq!(facts.len(), limit);
            assert_eq!(facts[0].outcome, ToolOutcome::Failure);
            if limit > 1 {
                assert_eq!(facts[1].outcome, ToolOutcome::Success);
                assert_ne!(facts[0].fingerprint, facts[1].fingerprint);
            }
        });
    }

    #[test_case(false, false ; "max_tokens")]
    #[test_case(true, false ; "completed_response")]
    #[test_case(true, true ; "final_revision")]
    fn malformed_top_level_waits_for_final_response(complete: bool, revised: bool) {
        smol::block_on(async {
            let mut ctx = crate::tools::test_support::stub_ctx(&crate::AgentMode::Build);
            let (executed, effects) = flume::unbounded();
            ctx.local_tools = Arc::new(HashMap::from([(
                READ.into(),
                crate::tools::local_tool(move |input, _| {
                    let executed = executed.clone();
                    Box::pin(async move {
                        executed.send(input).unwrap();
                        Ok(String::new())
                    })
                }),
            )]));
            ctx.json_repair.register_definitions(&json!([{"name":READ,"input_schema":{"type":"object","properties":{"command":{"type":"string"}},"required":["command"]}}]));
            let runs = Arc::new(SpeculativeRuns::new(&ctx, None));
            let (tx, rx) = flume::unbounded();
            let marker = invalid_tool_input(MALFORMED_COMMAND);
            for event in [
                ProviderEvent::ToolUseStart {
                    id: TOOL_ID.into(),
                    name: READ.into(),
                    source_ordinal: None,
                },
                ProviderEvent::ToolInputDelta {
                    id: TOOL_ID.into(),
                    delta: MALFORMED_COMMAND.into(),
                },
                ProviderEvent::ToolInputReady {
                    id: TOOL_ID.into(),
                    name: READ.into(),
                    input: marker.clone(),
                    invalid_input: Some(InvalidToolInput {
                        raw: MALFORMED_COMMAND.into(),
                        complete: true,
                        clipped: false,
                    }),
                },
            ] {
                tx.send(event).unwrap();
            }
            drop(tx);
            forward_provider_events(
                rx,
                None,
                false,
                Some(Arc::clone(&runs)),
                CallIds::default(),
                None,
                None,
            )
            .await;
            assert!(!runs.has_admitted());
            assert!(effects.is_empty());
            assert!(ctx.json_repair.invalid_input(TOOL_ID).is_none());
            let input = if revised {
                json!({"command":COMMAND})
            } else {
                marker
            };
            let mut response = StreamResponse {
                message: Message {
                    content: vec![ContentBlock::tool_use(TOOL_ID, READ, input.clone())],
                    ..Message::default()
                },
                stop_reason: Some(if complete {
                    StopReason::ToolUse
                } else {
                    StopReason::MaxTokens
                }),
                ..StreamResponse::default()
            };
            if !revised {
                response.invalid_tool_inputs.insert(
                    TOOL_ID.into(),
                    InvalidToolInput {
                        raw: MALFORMED_COMMAND.into(),
                        complete,
                        clipped: false,
                    },
                );
            }
            runs.finalize(&mut response);
            runs.settled().await;
            let done = runs.claim(TOOL_ID, READ, &input).unwrap().finish().await;
            assert_eq!(done.is_error, !complete);
            if complete {
                assert_eq!(effects.try_recv().unwrap(), json!({"command":COMMAND}));
            }
            runs.finalize(&mut response);
            runs.settled().await;
            assert!(effects.is_empty());
        });
    }

    struct AdmissionFailureProvider {
        calls: AtomicUsize,
        batch: bool,
        status: u16,
        wait_for_cancel: bool,
    }

    impl Provider for AdmissionFailureProvider {
        fn stream_message<'a>(
            &'a self,
            _: &'a Model,
            _: &'a [Message],
            _: &'a str,
            _: &'a Value,
            events: &'a flume::Sender<ProviderEvent>,
            _: RequestOptions,
            _: Option<&'a CacheKey>,
        ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
            Box::pin(async move {
                if self.calls.fetch_add(1, Ordering::SeqCst) > 0 {
                    return Ok(StreamResponse::default());
                }
                events
                    .send(ProviderEvent::ThinkingDelta {
                        text: PARTIAL_REASONING.into(),
                    })
                    .unwrap();
                events
                    .send(ProviderEvent::TextDelta {
                        text: PARTIAL_TEXT.into(),
                    })
                    .unwrap();
                events
                    .send(ProviderEvent::ToolUseStart {
                        id: TOOL_ID.into(),
                        name: if self.batch { BATCH } else { READ }.into(),
                        source_ordinal: None,
                    })
                    .unwrap();
                let delta = if self.batch {
                    format!("{{\"tool_calls\":[{{\"tool\":\"{READ}\",\"parameters\":{{}}}},")
                } else {
                    "{}".into()
                };
                events
                    .send(ProviderEvent::ToolInputDelta {
                        id: TOOL_ID.into(),
                        delta,
                    })
                    .unwrap();
                if self.wait_for_cancel {
                    return pending().await;
                }
                Err(AgentError::api(self.status, TRANSPORT_FAILURE))
            })
        }

        fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[test_case(false, 503, false ; "top_level_transport")]
    #[test_case(true, 503, false ; "unfinished_batch_transport")]
    #[test_case(false, 401, false ; "admitted_auth_failure")]
    #[test_case(false, 503, true ; "top_level_user_cancellation")]
    #[test_case(true, 503, true ; "unfinished_batch_user_cancellation")]
    fn admitted_calls_settle_without_transport_replay(batch: bool, status: u16, cancelled: bool) {
        smol::block_on(async {
            let (events, _rx) = flume::unbounded();
            let sender = EventSender::new(events, 0);
            let mut ctx = crate::tools::test_support::stub_ctx_with(
                &crate::AgentMode::Build,
                Some(&sender),
                None,
            );
            ctx.registry
                .register(
                    Arc::new(batch::BatchTool),
                    ToolSource::Native {
                        owner: crate::tools::native::OWNER.into(),
                        contract: BATCH.into(),
                        trusted: true,
                    },
                )
                .unwrap();
            let executed = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&executed);
            let (effect, effects) = flume::unbounded();
            let (cancel, token) = CancelToken::new();
            let mut cancel = Some(cancel);
            ctx.cancel = token;
            ctx.local_tools = Arc::new(HashMap::from([(
                READ.into(),
                crate::tools::local_tool(move |_, _| {
                    let count = Arc::clone(&count);
                    let effect = effect.clone();
                    Box::pin(async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        effect.send(()).unwrap();
                        if cancelled {
                            return pending().await;
                        }
                        Ok(String::new())
                    })
                }),
            )]));
            let runs = Arc::new(SpeculativeRuns::new(&ctx, None));
            let provider = AdmissionFailureProvider {
                calls: AtomicUsize::new(0),
                batch,
                status,
                wait_for_cancel: cancelled,
            };
            let tools = json!([]);
            let nudge = Nudge::default();
            let mut retry = StreamRetry::default();
            for _ in 0..MAX_RETRIES {
                retry.state.decide(Some(Duration::ZERO));
            }
            let request = stream_with_retry(
                &provider,
                &ctx.model,
                &[],
                "",
                &tools,
                &sender,
                &ctx.cancel,
                &nudge,
                RequestOptions::default(),
                None,
                Some(&runs),
                CallIds::default(),
                &mut retry,
                None,
                None,
            );
            let result = futures_lite::future::race(request, async {
                if cancelled {
                    effects.recv_async().await.unwrap();
                    cancel.take().unwrap().cancel();
                }
                pending().await
            })
            .await;
            let Err(StreamError::Partial {
                mut response,
                error,
            }) = result
            else {
                panic!("expected an admitted partial response");
            };
            runs.settled().await;
            assert_eq!(retry.state.attempts(), MAX_RETRIES);
            assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
            assert_eq!(executed.load(Ordering::SeqCst), 1);
            assert_eq!(matches!(error, AgentError::Cancelled), cancelled);
            assert!(
                matches!(&response.message.content[0], ContentBlock::Thinking {
                thinking,
                interrupted: true,
                ..
            } if thinking == PARTIAL_REASONING)
            );
            assert_eq!(response.message.first_text_content(), Some(PARTIAL_TEXT));
            assert!(response.message.reasoning_source.is_some());
            let uses: Vec<_> = response.message.tool_uses().collect();
            assert_eq!(uses.len(), 1);
            let (id, name, input) = uses[0];
            let done = runs.claim(id, name, input).unwrap().finish().await;
            assert_eq!(done.is_error, cancelled);
            assert_eq!(done.id, TOOL_ID);
            runs.finalize(&mut response);
            runs.settled().await;
            assert_eq!(executed.load(Ordering::SeqCst), 1);
        });
    }

    #[test_case(false ; "streamed_json")]
    #[test_case(true ; "done_only")]
    fn top_level_call_executes_while_response_channel_remains_open(done_only: bool) {
        smol::block_on(async {
            let (etx, erx) = flume::unbounded();
            let sender = EventSender::new(etx, 0);
            let mut ctx = crate::tools::test_support::stub_ctx_with(
                &crate::AgentMode::Build,
                Some(&sender),
                None,
            );
            let (executed, effects) = flume::unbounded();
            ctx.local_tools = Arc::new(HashMap::from([(
                READ.into(),
                crate::tools::local_tool(move |_, ctx| {
                    let executed = executed.clone();
                    Box::pin(async move {
                        ctx.live_sink
                            .as_ref()
                            .unwrap()
                            .send(ToolLive::Annotation(LIVE_ANNOTATION.into()))
                            .unwrap();
                        executed.send(()).unwrap();
                        Ok(String::new())
                    })
                }),
            )]));
            let runs = Arc::new(SpeculativeRuns::new(&ctx, None));
            let (ptx, prx) = flume::unbounded();
            let forwarding = smol::spawn({
                let runs = Arc::clone(&runs);
                let sender = sender.clone();
                async move {
                    forward_provider_events(
                        prx,
                        Some(&sender),
                        false,
                        Some(runs),
                        CallIds::default(),
                        None,
                        None,
                    )
                    .await
                }
            });
            ptx.send(ProviderEvent::ToolAliases {
                aliases: Some(Arc::new(HashMap::from([(WIRE_READ.into(), READ.into())]))),
            })
            .unwrap();
            let input = json!({"path": "a.rs"});
            ptx.send(ProviderEvent::ToolUseStart {
                id: INCOMPLETE_ID.into(),
                name: WIRE_READ.into(),
                source_ordinal: None,
            })
            .unwrap();
            ptx.send(ProviderEvent::ToolInputDelta {
                id: INCOMPLETE_ID.into(),
                delta: "{".into(),
            })
            .unwrap();
            if done_only {
                ptx.send(ProviderEvent::ToolInputReady {
                    id: TOOL_ID.into(),
                    name: WIRE_READ.into(),
                    input: input.clone(),
                    invalid_input: None,
                })
                .unwrap();
            } else {
                ptx.send(ProviderEvent::ToolUseStart {
                    id: TOOL_ID.into(),
                    name: WIRE_READ.into(),
                    source_ordinal: None,
                })
                .unwrap();
                ptx.send(ProviderEvent::ToolInputDelta {
                    id: TOOL_ID.into(),
                    delta: input.to_string(),
                })
                .unwrap();
            }
            effects.recv_async().await.unwrap();
            ptx.send(ProviderEvent::ToolInputReady {
                id: TOOL_ID.into(),
                name: WIRE_READ.into(),
                input: input.clone(),
                invalid_input: None,
            })
            .unwrap();
            ptx.send(ProviderEvent::TextDelta {
                text: String::new(),
            })
            .unwrap();
            drop(ptx);
            forwarding.await;
            runs.settled().await;
            assert!(effects.is_empty());
            assert!(
                !runs
                    .claim(TOOL_ID, READ, &input)
                    .unwrap()
                    .finish()
                    .await
                    .is_error
            );
            let events: Vec<_> = erx.drain().map(|event| event.event).collect();
            let preview = events
                .iter()
                .position(|event| matches!(event, AgentEvent::ToolInputDelta { .. }))
                .unwrap();
            let start = events
                .iter()
                .position(|event| matches!(event, AgentEvent::ToolStart(_)))
                .unwrap();
            assert!(preview < start);
            let live = events.iter().position(|event| matches!(event, AgentEvent::ToolAnnotation { id, annotation } if id == TOOL_ID && annotation == LIVE_ANNOTATION)).unwrap();
            let done = events
                .iter()
                .position(|event| matches!(event, AgentEvent::ToolDone(_)))
                .unwrap();
            assert!(start < live && live < done);
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, AgentEvent::ToolDone(_)))
                    .count(),
                1
            );
        });
    }

    #[test_case(r#"{"value":"é \\\" } ]", "nested":[{}]}"# ; "escapes_unicode_nesting")]
    #[test_case(r#"[{}, {"x": true}]"# ; "array")]
    fn completed_input_is_detected_at_every_fragment_boundary(raw: &str) {
        let expected: Value = serde_json::from_str(raw).unwrap();
        for split in raw.char_indices().map(|(index, _)| index) {
            let mut frame = InputFrame::default();
            assert!(frame.absorb(&raw[..split]).is_none());
            assert_eq!(frame.absorb(&raw[split..]), Some(expected.clone()));
            assert!(frame.absorb(raw).is_none());
        }
    }

    #[test_case("42" ; "scalar_waits")]
    #[test_case("{\"value\":\"unterminated" ; "unfinished_string")]
    #[test_case("{}{}" ; "multiple_values")]
    fn incomplete_or_ambiguous_input_never_admits(raw: &str) {
        assert!(InputFrame::default().absorb(raw).is_none());
    }

    const WRITE: &str = "file_write";
    const EDIT: &str = "file_edit";
    const PATCH: &str = "file_apply_patch";
    const BATCH: &str = "batch";
    const READ: &str = "file_read";
    const SHELL: &str = "shell";
    const MEMORY: &str = "memory";
    /// A body long enough to cross the first step and reach the second.
    const STEPPED_LINES: usize = 9;
    const THRESHOLD_LINES: usize = 4;
    const SHORT_LINES: usize = 3;
    const FIRST_STEP: &str = "5+ lines";
    const SECOND_STEP: &str = "10+ lines";
    /// The escape a body newline arrives as, and the pair that only looks like
    /// one: a backslash that is itself escaped, then a literal `n`.
    const NEWLINE: &str = r"\n";
    const ESCAPED_BACKSLASH: &str = r"\\n";

    /// Every tool-input event a run of provider events publishes, in order.
    fn deltas(tool: &str, fragments: &[&str]) -> Vec<AgentEvent> {
        let (ptx, prx) = flume::unbounded();
        ptx.send(ProviderEvent::ToolUseStart {
            id: TOOL_ID.into(),
            name: tool.into(),
            source_ordinal: None,
        })
        .unwrap();
        for fragment in fragments {
            ptx.send(ProviderEvent::ToolInputDelta {
                id: TOOL_ID.into(),
                delta: (*fragment).into(),
            })
            .unwrap();
        }
        drop(ptx);

        let (etx, erx) = flume::unbounded();
        let sender = crate::EventSender::new(etx, 0);
        smol::block_on(forward_provider_events(
            prx,
            Some(&sender),
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));
        drop(sender);
        erx.drain()
            .map(|envelope| envelope.event)
            .filter(|event| matches!(event, AgentEvent::ToolInputDelta { .. }))
            .collect()
    }

    /// The early start, end to end: a batch whose whole argument lands in one
    /// fragment starts every child from that fragment, and each reports on a
    /// roster the reader was given first.
    #[test]
    fn a_batch_starts_its_children_from_the_fragment_that_closed_them() {
        let (etx, erx) = flume::unbounded();
        let sender = crate::EventSender::new(etx, 0);
        let mut ctx = crate::tools::test_support::stub_ctx_with(
            &crate::AgentMode::Build,
            Some(&sender),
            None,
        );
        ctx.registry
            .register(
                Arc::new(batch::BatchTool),
                ToolSource::Native {
                    owner: crate::tools::native::OWNER.into(),
                    contract: crate::tools::BATCH_TOOL_NAME.into(),
                    trusted: true,
                },
            )
            .unwrap();
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&ran);
        ctx.local_tools = std::sync::Arc::new(std::collections::HashMap::from([(
            READ.into(),
            crate::tools::local_tool(move |_, _| {
                let count = std::sync::Arc::clone(&count);
                Box::pin(async move {
                    count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(String::new())
                })
            }),
        )]));
        let runs = Arc::new(SpeculativeRuns::new(&ctx, None));

        let (ptx, prx) = flume::unbounded();
        ptx.send(ProviderEvent::ToolUseStart {
            id: TOOL_ID.into(),
            name: BATCH.into(),
            source_ordinal: None,
        })
        .unwrap();
        ptx.send(ProviderEvent::ToolInputDelta {
            id: TOOL_ID.into(),
            delta: format!(
                r#"{{"tool_calls": [{{"tool": "{READ}", "parameters": {{"path": "a.rs"}}}}, {{"tool": "{READ}", "parameters": {{"path": "b.rs"}}}}]}}"#
            ),
        })
        .unwrap();
        drop(ptx);
        smol::block_on(async {
            forward_provider_events(
                prx,
                Some(&sender),
                false,
                Some(Arc::clone(&runs)),
                CallIds::default(),
                None,
                None,
            )
            .await;
            runs.settled().await;
        });
        drop(sender);

        let events: Vec<_> = erx.drain().map(|envelope| envelope.event).collect();
        let roster = events.iter().position(|event| {
            matches!(
                event,
                AgentEvent::ToolInputDelta {
                    roster: Some(_),
                    ..
                }
            )
        });
        let progress = events
            .iter()
            .position(|event| matches!(event, AgentEvent::BatchProgress(_)));
        assert_eq!(
            ran.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "both children start from the fragment that closed them"
        );
        assert!(
            roster < progress,
            "the roster is published before the children report on it: {roster:?} then {progress:?}"
        );
    }

    #[test]
    fn progress_only_forwarding_hides_model_output() {
        let (ptx, prx) = flume::unbounded();
        ptx.send(ProviderEvent::TextDelta {
            text: "private evaluator output".into(),
        })
        .unwrap();
        ptx.send(ProviderEvent::PromptProgress {
            processed: 100,
            total: 1_000,
            cache: 50,
        })
        .unwrap();
        drop(ptx);

        let (etx, erx) = flume::unbounded();
        let sender = crate::EventSender::new(etx, 0);
        let forwarded = smol::block_on(forward_provider_events(
            prx,
            Some(&sender),
            true,
            None,
            CallIds::default(),
            None,
            None,
        ));
        drop(sender);
        let events: Vec<_> = erx.drain().map(|envelope| envelope.event).collect();

        assert_eq!(forwarded.streamed, "private evaluator output");
        assert!(forwarded.forwarded);
        assert!(matches!(
            events.as_slice(),
            [
                AgentEvent::PromptProgress {
                    processed: 100,
                    total: 1_000,
                    cache: 50,
                },
                AgentEvent::PromptProgress {
                    processed: 0,
                    total: 0,
                    cache: 0,
                },
            ]
        ));
    }

    fn prefill(processed: u32) -> ProviderEvent {
        ProviderEvent::PromptProgress {
            processed,
            total: PROMPT,
            cache: 0,
        }
    }

    /// What reaches the client of each event, as `P<processed>` for progress and `T` for text.
    fn forwarded_kinds(provider: Vec<ProviderEvent>) -> Vec<String> {
        let (ptx, prx) = flume::unbounded();
        for event in provider {
            ptx.send(event).unwrap();
        }
        drop(ptx);
        let (etx, erx) = flume::unbounded();
        let sender = EventSender::new(etx, PREFILL_RUN);
        smol::block_on(forward_provider_events(
            prx,
            Some(&sender),
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));
        drop(sender);
        erx.drain()
            .map(|envelope| match envelope.event {
                AgentEvent::PromptProgress {
                    processed, total, ..
                } => format!("P{processed}/{total}"),
                AgentEvent::TextDelta { .. } => "T".to_owned(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test_case(vec![prefill(PREFILLED)], &["P100/1000", "P0/0"]; "ends_without_an_answer")]
    #[test_case(
        vec![prefill(PREFILLED), ProviderEvent::TextDelta { text: ANSWER.into() }],
        &["P100/1000", "P0/0", "T"];
        "ends_when_the_answer_starts"
    )]
    #[test_case(vec![prefill(PROMPT)], &["P1000/1000"]; "already_done")]
    #[test_case(vec![ProviderEvent::TextDelta { text: ANSWER.into() }], &["T"]; "never_prefilled")]
    #[test_case(
        vec![prefill(PREFILLED), ProviderEvent::TextDelta { text: ANSWER.into() }, ProviderEvent::TextDelta { text: ANSWER.into() }],
        &["P100/1000", "P0/0", "T", "T"];
        "ends_once"
    )]
    #[test_case(
        vec![prefill(PREFILLED), ProviderEvent::TextDelta { text: ANSWER.into() }, prefill(PREFILLED), ProviderEvent::TextDelta { text: ANSWER.into() }],
        &["P100/1000", "P0/0", "T", "T"];
        "a_late_ping_neither_reopens_nor_ends_it_again"
    )]
    fn a_request_that_prefilled_says_when_prefill_ends(
        provider: Vec<ProviderEvent>,
        expected: &[&str],
    ) {
        assert_eq!(forwarded_kinds(provider), expected);
    }

    /// Every preview published, in order. `None` fragments are dropped, so the
    /// result is exactly what a reader repaints.
    fn previews(tool: &str, fragments: &[&str]) -> Vec<String> {
        deltas(tool, fragments)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { preview, .. } => preview,
                _ => None,
            })
            .collect()
    }

    fn sizes(tool: &str, fragments: &[&str]) -> Vec<String> {
        deltas(tool, fragments)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { size, .. } => size,
                _ => None,
            })
            .collect()
    }

    /// Every roster published, in order, as the tools each row names.
    fn rosters(fragments: &[&str]) -> Vec<Vec<String>> {
        deltas(BATCH, fragments)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { roster, .. } => roster,
                _ => None,
            })
            .map(|entries| entries.into_iter().map(|entry| entry.tool).collect())
            .collect()
    }

    /// The decoded body, reassembled the way a reader accumulates it.
    fn published_body(tool: &str, fragments: &[&str]) -> String {
        deltas(tool, fragments)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { body, .. } => body,
                _ => None,
            })
            .collect()
    }

    /// A named file followed by one body newline per fragment.
    fn body(newlines: usize) -> Vec<&'static str> {
        let mut fragments = vec![r#"{"filePath": "a.rs", "content": "first"#];
        fragments.extend(std::iter::repeat_n(NEWLINE, newlines));
        fragments
    }

    #[test]
    fn a_preview_is_published_only_when_it_changes() {
        let published = previews("shell", &[r#"{"comm"#, r#"and": "ec"#, "ho", r#" hi"}"#]);
        assert_eq!(published, ["ec", "echo", "echo hi"]);
    }

    #[test]
    fn a_settled_preview_ignores_the_rest_of_the_arguments() {
        let published = previews(
            EDIT,
            &[
                r#"{"filePath": "a.rs""#,
                r#", "oldString": "one""#,
                r#", "newString": "two"}"#,
            ],
        );
        assert_eq!(published, ["a.rs"]);
    }

    #[test]
    fn a_tool_with_nothing_short_to_show_publishes_no_preview() {
        assert!(previews("code", &[r#"{"code": "return 1"}"#]).is_empty());
    }

    /// A batch used to spend its whole stream as the bare word `Batching`,
    /// then produce every child at once. Its children are its headline, so
    /// they arrive as they are written.
    #[test]
    fn a_batch_publishes_its_children_as_they_are_named() {
        let rosters = rosters(&[
            r#"{"tool_calls": [{"tool": "file_read", "parameters": {"filePath": "a.rs"}}"#,
            r#", {"tool": "shell", "parameters": {"command": "ls"}}]}"#,
        ]);
        assert_eq!(
            rosters,
            [
                vec![READ.to_owned()],
                vec![READ.to_owned(), SHELL.to_owned()]
            ]
        );
    }

    /// The count is the header a batch keeps once it runs, so the row it draws
    /// while streaming is the row it settles on.
    #[test]
    fn a_batch_counts_its_children_in_the_header_it_will_keep() {
        let published = previews(
            BATCH,
            &[
                r#"{"tool_calls": [{"tool": "file_read", "parameters": {"filePath": "a.rs"}}"#,
                r#", {"tool": "shell", "parameters": {"command": "ls"}}]}"#,
            ],
        );
        assert_eq!(
            published,
            [batch::roster_header(1), batch::roster_header(2)]
        );
    }

    /// A todo list streams as the list itself, under the header the started
    /// call keeps, so neither the card nor its header moves when it runs.
    #[test]
    fn a_todo_write_publishes_its_list_under_the_header_it_will_keep() {
        const TODO_WRITE: &str = "todo_write";
        let fragments = [
            r#"{"todos": [{"content": "Read", "status": "completed"}"#,
            r#", {"content": "Write"#,
            r#"", "status": "in_progress"}]}"#,
        ];
        let lists: Vec<Vec<(String, TodoStatus)>> = deltas(TODO_WRITE, &fragments)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { todos, .. } => todos,
                _ => None,
            })
            .map(|items| {
                items
                    .into_iter()
                    .map(|item| (item.content, item.status))
                    .collect()
            })
            .collect();
        let read = ("Read".to_owned(), TodoStatus::Completed);
        let write = |status| ("Write".to_owned(), status);
        assert_eq!(
            lists,
            [
                vec![read.clone()],
                vec![read.clone(), write(TodoStatus::Pending)],
                vec![read, write(TodoStatus::InProgress)],
            ]
        );
        assert_eq!(
            previews(TODO_WRITE, &fragments),
            [todo_write::header(1), todo_write::header(2)]
        );
    }

    /// Only a batch has a roster, and nothing else may be mistaken for one.
    #[test]
    fn another_tools_arguments_publish_no_roster() {
        let carried = deltas(
            SHELL,
            &[r#"{"command": "ls", "tool_calls": [{"tool": "x"}]}"#],
        )
        .into_iter()
        .any(|event| {
            matches!(
                event,
                AgentEvent::ToolInputDelta {
                    roster: Some(_),
                    ..
                }
            )
        });
        assert!(!carried);
    }

    #[test]
    fn a_fragment_for_an_unannounced_call_is_dropped() {
        let (ptx, prx) = flume::unbounded();
        ptx.send(ProviderEvent::ToolInputDelta {
            id: TOOL_ID.into(),
            delta: r#"{"command": "ls"}"#.into(),
        })
        .unwrap();
        drop(ptx);

        let (etx, erx) = flume::unbounded();
        let sender = crate::EventSender::new(etx, 0);
        smol::block_on(forward_provider_events(
            prx,
            Some(&sender),
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));
        drop(sender);
        assert_eq!(erx.drain().count(), 0);
    }

    #[test]
    fn every_fragment_is_forwarded_verbatim_even_without_a_preview() {
        let fragments = [r#"{"code": ""#, "return 1", r#""}"#];
        let forwarded: Vec<String> = deltas("code", &fragments)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { delta, .. } => Some(delta),
                _ => None,
            })
            .collect();
        assert_eq!(forwarded, fragments);
    }

    /// Whether each tool-input event said its call's arguments were whole.
    fn completions(events: Vec<AgentEvent>) -> Vec<bool> {
        events
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { complete, .. } => Some(complete),
                _ => None,
            })
            .collect()
    }

    #[test_case(&[r#"{"command": "#, r#""ls -la"#, r#""}"#], &[false, false, true] ; "the_closing_brace")]
    #[test_case(&[r#"{"command": "echo }"#, r#""}"#], &[false, true] ; "a_brace_inside_a_string_closes_nothing")]
    fn only_the_fragment_that_closes_the_arguments_is_complete(
        fragments: &[&str],
        expected: &[bool],
    ) {
        assert_eq!(completions(deltas(SHELL, fragments)), expected);
    }

    #[test]
    fn a_call_that_arrives_whole_arrives_complete() {
        let (ptx, prx) = flume::unbounded();
        ptx.send(ProviderEvent::ToolInputReady {
            id: TOOL_ID.into(),
            name: SHELL.into(),
            input: serde_json::json!({ "command": "ls" }),
            invalid_input: None,
        })
        .unwrap();
        drop(ptx);

        let (etx, erx) = flume::unbounded();
        let sender = crate::EventSender::new(etx, 0);
        smol::block_on(forward_provider_events(
            prx,
            Some(&sender),
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));
        drop(sender);
        let events = erx.drain().map(|envelope| envelope.event).collect();
        assert_eq!(completions(events), [true]);
    }

    #[test]
    fn a_size_is_published_once_per_step() {
        assert_eq!(
            sizes(WRITE, &body(STEPPED_LINES)),
            [FIRST_STEP, SECOND_STEP]
        );
    }

    #[test]
    fn a_body_below_the_threshold_publishes_no_size() {
        assert!(sizes(WRITE, &body(SHORT_LINES)).is_empty());
    }

    #[test]
    fn a_tool_with_no_body_to_count_publishes_no_size() {
        assert!(sizes(READ, &body(STEPPED_LINES)).is_empty());
    }

    /// A long command is as long a wait as a long write, and a closed row has
    /// only the header to say so.
    #[test]
    fn a_command_is_counted_too() {
        let mut fragments = vec![r#"{"command": "first"#];
        fragments.extend(std::iter::repeat_n(NEWLINE, STEPPED_LINES));
        assert_eq!(sizes(SHELL, &fragments), [FIRST_STEP, SECOND_STEP]);
    }

    /// An edit is as long a wait as a write, and the header is the only place
    /// that says so before the call runs.
    #[test]
    fn an_edit_is_counted_too() {
        let mut fragments = vec![r#"{"filePath": "a.rs", "oldString": "gone", "newString": "one"#];
        fragments.extend(std::iter::repeat_n(NEWLINE, STEPPED_LINES));
        assert_eq!(sizes(EDIT, &fragments), [FIRST_STEP, SECOND_STEP]);
    }

    /// The case that left the header empty: an ordinary edit swaps a few lines
    /// for a few lines, and neither side reaches the floor alone. The old side
    /// also arrives first, so counting only the new one reports nothing until
    /// the stream is nearly over.
    #[test]
    fn an_ordinary_edit_is_counted_across_both_sides() {
        let fragments = [
            r#"{"filePath": "a.rs", "oldString": "one\ntwo\nthree""#,
            r#", "newString": "1\n2\n3"}"#,
        ];
        assert_eq!(sizes(EDIT, &fragments), [FIRST_STEP]);
    }

    /// A patch is named while it streams the way a write is, except that its
    /// files come out of the envelope rather than an argument of their own.
    #[test]
    fn a_patch_names_its_files_as_they_arrive() {
        let fragments = [
            r#"{"patchText": "*** Begin Patch\n*** Update File: a.rs\n"#,
            r"-one\n+two\n",
            r#"*** Delete File: b.rs\n*** End Patch"}"#,
        ];
        assert_eq!(previews(PATCH, &fragments), ["a.rs", "a.rs, b.rs"]);
    }

    /// The card draws the file a patch is writing as it grows, the way a
    /// write's body is drawn, and the files before it stay whole.
    #[test]
    fn a_patch_publishes_the_file_it_is_writing_as_it_grows() {
        let fragments = [
            r#"{"patchText": "*** Begin Patch\n*** Update File: a.rs\n-on"#,
            r"e\n+two\n",
            r"*** Add File: b.rs\n+ne",
            r#"w\n*** End Patch"}"#,
        ];
        let published: Vec<Vec<(String, String)>> = deltas(PATCH, &fragments)
            .into_iter()
            .filter_map(|event| match event {
                AgentEvent::ToolInputDelta { patch, .. } => patch,
                _ => None,
            })
            .map(|files| {
                files
                    .into_iter()
                    .map(|file| (file.path, file.patch))
                    .collect()
            })
            .collect();
        let file = |path: &str, patch: &str| (path.to_owned(), patch.to_owned());
        assert_eq!(
            published,
            [
                vec![file("a.rs", "@@\n-on\n")],
                vec![file("a.rs", "@@\n-one\n+two\n")],
                vec![file("a.rs", "@@\n-one\n+two\n"), file("b.rs", "@@\n+ne\n")],
                vec![file("a.rs", "@@\n-one\n+two\n"), file("b.rs", "@@\n+new\n")],
            ]
        );
    }

    #[test]
    fn a_body_is_published_as_it_is_decoded() {
        let fragments = [r#"{"filePath": "a.rs", "content": "fn x"#, r#"() {}"}"#];
        assert_eq!(published_body(WRITE, &fragments), "fn x() {}");
    }

    #[test]
    fn a_tool_with_no_body_publishes_none() {
        assert!(published_body(READ, &[r#"{"filePath": "a.rs"}"#]).is_empty());
    }

    /// A note is drawn while it arrives, and the row it is drawn under is the
    /// row the call settles on rather than a prefix of it.
    #[test]
    fn a_note_is_published_under_the_header_it_will_settle_on() {
        let fragments = [
            r#"{"command": "write", "path": "notes.md", "content": "one"#,
            r#"\ntwo"}"#,
        ];
        assert_eq!(published_body(MEMORY, &fragments), "one\ntwo");
        assert_eq!(
            previews(MEMORY, &fragments).last().map(String::as_str),
            Some("write notes.md")
        );
    }

    /// A preview built from several arguments need never complete, so the
    /// buffer feeding it is given up on the way one that never appears is.
    #[test]
    fn a_composite_preview_stops_buffering_past_the_scan_cap() {
        let mut pending = PendingInput::new(TOOL_ID.into(), MEMORY.into(), false, None);
        pending.absorb(r#"{"command": "write", "content": ""#);
        pending.absorb(&"x".repeat(tool_preview::PREVIEW_SCAN_CAP));
        assert!(pending.settled);
        assert!(pending.json.is_empty());
    }

    /// The header is one space-joined line, so the body is the only thing that
    /// can show a command the way it was written.
    #[test]
    fn a_command_is_published_as_a_body_and_previewed_as_a_line() {
        let fragments = [r#"{"command": "cd /tmp\nl"#, r#"s -la"}"#];
        assert_eq!(published_body(SHELL, &fragments), "cd /tmp\nls -la");
        assert_eq!(
            previews(SHELL, &fragments).last().map(String::as_str),
            Some("cd /tmp ls -la")
        );
    }

    /// A half-written diff is worse than the line count beside it, so these
    /// two are counted into the header and nothing else.
    #[test_case(EDIT, r#"{"filePath": "a.rs", "oldString": "one", "newString": "two"#
        ; "an_edit_publishes_no_body")]
    #[test_case(PATCH, r#"{"patchText": "*** Update File: a.rs\n-one\n+two"#
        ; "a_patch_publishes_no_body")]
    fn a_body_that_is_only_a_diff_is_counted_but_never_published(tool: &str, opening: &str) {
        let mut fragments = vec![opening];
        fragments.extend(std::iter::repeat_n(NEWLINE, STEPPED_LINES));
        assert!(published_body(tool, &fragments).is_empty());
        assert_eq!(sizes(tool, &fragments), [FIRST_STEP, SECOND_STEP]);
    }

    #[test]
    fn an_escaped_backslash_is_not_a_newline() {
        let mut fragments = body(THRESHOLD_LINES);
        fragments.extend(std::iter::repeat_n(ESCAPED_BACKSLASH, STEPPED_LINES));
        assert_eq!(sizes(WRITE, &fragments), [FIRST_STEP]);
    }

    #[test]
    fn an_escape_split_across_two_fragments_is_still_counted() {
        let mut fragments = vec![r#"{"filePath": "a.rs", "content": "first"#];
        for _ in 0..THRESHOLD_LINES {
            fragments.extend([r"\", "n"]);
        }
        assert_eq!(sizes(WRITE, &fragments), [FIRST_STEP]);
    }

    #[test]
    fn the_headline_settles_while_the_counter_keeps_reading() {
        let fragments = body(STEPPED_LINES);
        assert_eq!(previews(WRITE, &fragments), ["a.rs"]);
        assert_eq!(sizes(WRITE, &fragments), [FIRST_STEP, SECOND_STEP]);
    }

    #[test]
    fn tool_use_names_canonicalized() {
        let mut message = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Text { text: "hi".into() },
                ContentBlock::tool_use("t1", "functions.bash", json!({})),
                ContentBlock::tool_use("t2", "read", json!({})),
                ContentBlock::tool_use("t3", "my_functions.x", json!({})),
            ],
            ..Default::default()
        };
        canonicalize_tool_names(&mut message);
        let names: Vec<&str> = message.tool_uses().map(|(_, name, _)| name).collect();
        assert_eq!(names, ["bash", "read", "my_functions.x"]);
    }

    fn thinking_durations(message: &Message) -> Vec<Option<u64>> {
        message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Thinking { duration_ms, .. } => Some(*duration_ms),
                _ => None,
            })
            .collect()
    }

    fn thinking_message(blocks: usize) -> Message {
        Message {
            role: Role::Assistant,
            content: (0..blocks)
                .map(|index| ContentBlock::thinking(format!("reasoning {index}"), None))
                .chain([ContentBlock::Text { text: "hi".into() }])
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn reasoning_durations_pair_with_thinking_blocks_in_order() {
        let mut message = thinking_message(2);
        attach_reasoning_durations(
            &mut message,
            &[Duration::from_millis(9_700), Duration::from_millis(1_800)],
        );
        assert_eq!(thinking_durations(&message), [Some(9_700), Some(1_800)]);
    }

    #[test]
    fn surplus_thinking_blocks_stay_untimed() {
        let mut message = thinking_message(3);
        attach_reasoning_durations(&mut message, &[Duration::from_millis(42)]);
        assert_eq!(thinking_durations(&message), [Some(42), None, None]);
    }

    #[test]
    fn surplus_durations_are_dropped() {
        let mut message = thinking_message(1);
        attach_reasoning_durations(
            &mut message,
            &[Duration::from_millis(42), Duration::from_millis(7)],
        );
        assert_eq!(thinking_durations(&message), [Some(42)]);
    }

    #[test]
    fn opaque_thinking_does_not_consume_a_visible_duration() {
        let mut message = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::thinking(String::new(), None),
                ContentBlock::thinking("visible".into(), None),
            ],
            ..Default::default()
        };

        attach_reasoning_durations(&mut message, &[Duration::from_millis(42)]);

        assert_eq!(thinking_durations(&message), [None, Some(42)]);
    }

    #[test]
    fn thinking_runs_are_timed_separately_and_flushed_at_stream_end() {
        let (tx, rx) = flume::unbounded();
        for event in [
            ProviderEvent::ThinkingDelta { text: "a".into() },
            ProviderEvent::ThinkingDelta { text: "b".into() },
            ProviderEvent::TextDelta { text: "x".into() },
            ProviderEvent::ThinkingDelta { text: "c".into() },
        ] {
            tx.send(event).unwrap();
        }
        drop(tx);

        let forwarded = smol::block_on(forward_provider_events(
            rx,
            None,
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));
        assert_eq!(forwarded.streamed, "x");
        assert_eq!(forwarded.reasoning.len(), 2);
        assert_eq!(forwarded.reasoning[0].text, "ab");
        assert_eq!(forwarded.reasoning[1].text, "c");
    }

    #[test]
    fn provider_reasoning_boundary_splits_streamed_blocks() {
        let (tx, rx) = flume::unbounded();
        for event in [
            ProviderEvent::ThinkingProgress {
                estimated_tokens: None,
            },
            ProviderEvent::ThinkingProgress {
                estimated_tokens: Some(100),
            },
            ProviderEvent::ThinkingBoundary,
            ProviderEvent::ThinkingProgress {
                estimated_tokens: None,
            },
            ProviderEvent::ThinkingDelta { text: "fir".into() },
            ProviderEvent::ThinkingProgress {
                estimated_tokens: Some(50),
            },
            ProviderEvent::ThinkingDelta { text: "st".into() },
            ProviderEvent::ThinkingBoundary,
            ProviderEvent::ThinkingDelta {
                text: "second".into(),
            },
        ] {
            tx.send(event).unwrap();
        }
        drop(tx);

        let forwarded = smol::block_on(forward_provider_events(
            rx,
            None,
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));
        assert_eq!(forwarded.reasoning.len(), 2);
        assert_eq!(forwarded.reasoning[0].text, "first");
        assert_eq!(forwarded.reasoning[1].text, "second");
    }

    /// A prefill ping arriving mid-thought used to end the run, so one thinking
    /// block became several and kept only the first, which is why a restored
    /// transcript reported milliseconds for a thought that took seconds.
    #[test]
    fn a_prefill_ping_does_not_cut_a_thought_in_two() {
        let (tx, rx) = flume::unbounded();
        for event in [
            ProviderEvent::ThinkingDelta {
                text: "first".into(),
            },
            ProviderEvent::PromptProgress {
                processed: 1,
                total: 2,
                cache: 0,
            },
            ProviderEvent::ThinkingDelta {
                text: " second".into(),
            },
        ] {
            tx.send(event).unwrap();
        }
        drop(tx);

        let forwarded = smol::block_on(forward_provider_events(
            rx,
            None,
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));

        assert_eq!(forwarded.reasoning.len(), 1);
        assert_eq!(forwarded.reasoning[0].text, "first second");
    }

    #[test]
    fn a_stream_without_reasoning_reports_no_durations() {
        let (tx, rx) = flume::unbounded();
        tx.send(ProviderEvent::TextDelta { text: "x".into() })
            .unwrap();
        drop(tx);

        let forwarded = smol::block_on(forward_provider_events(
            rx,
            None,
            false,
            None,
            CallIds::default(),
            None,
            None,
        ));
        assert!(forwarded.reasoning.is_empty());
    }

    #[test]
    fn a_reported_api_error_leaves_the_provider_body_behind() {
        let error = AgentError::api(400, SECRET_BODY);
        let reported = error_description(&error);
        assert!(!reported.contains("private"));
        assert_eq!(reported, "API error (400)");
    }
}
