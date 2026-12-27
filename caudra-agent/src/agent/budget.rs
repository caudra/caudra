//! Caps and spend for a run nobody steers turn by turn, such as the learner
//! or a side question beside the conversation, read from the events it sends.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use caudra_providers::{Billing, Model, StreamResponse, TokenUsage};
use caudra_storage::StateDir;
use caudra_storage::sessions::{SessionError, StoredTokenUsage, add_cost};
use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage, UsageLedger};
use thiserror::Error;
use tracing::warn;

use super::aside::ASIDE_TOOLS_SPENT;
use crate::memory::compactor::Ledger;
use crate::session::persist::Spend;
use crate::types::{AgentEvent, EventSender, TurnCompleteEvent};

/// Calls that end together write one after another. Left to the database's own lock, one of them
/// can wait past its timeout, and its spend is lost.
static LEDGER_WRITES: Mutex<()> = Mutex::new(());

/// The tool calls, and the tokens, one run may spend before it is stopped,
/// with what it has spent so far.
///
/// The tokens counted are the ones the run processed afresh: every request's
/// output, and the input no cache served, `input + cache_creation` on every
/// provider, of every request after the first. The first request's prompt is
/// what the run was handed, so a cold cache spends none of the budget on it.
/// Cache reads never count.
#[derive(Debug, Clone)]
pub struct RunBudget {
    max_tool_calls: usize,
    max_tokens: u64,
    calls: usize,
    tokens: u64,
    requests: usize,
    /// The `code` calls' host calls seen so far, by call id and index, when
    /// they count as tool calls of their own.
    hosted: Option<BTreeSet<(String, usize)>>,
    /// Tools whose calls count against a cap of their own instead.
    reads: Option<Reads>,
}

/// Calls of some tools, counted apart from the rest.
#[derive(Debug, Clone)]
struct Reads {
    tools: &'static [&'static str],
    max: usize,
    calls: usize,
}

/// The cap a run went past.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Overrun {
    #[error("made too many tool calls")]
    ToolCalls,
    #[error("spent too many tokens")]
    Tokens,
}

impl RunBudget {
    pub const fn new(max_tool_calls: usize, max_tokens: u64) -> Self {
        Self::build(max_tool_calls, max_tokens, None)
    }

    /// A budget that also counts each call a `code` snippet makes on the host
    /// as a tool call.
    pub const fn counting_host_calls(max_tool_calls: usize, max_tokens: u64) -> Self {
        Self::build(max_tool_calls, max_tokens, Some(BTreeSet::new()))
    }

    const fn build(
        max_tool_calls: usize,
        max_tokens: u64,
        hosted: Option<BTreeSet<(String, usize)>>,
    ) -> Self {
        Self {
            max_tool_calls,
            max_tokens,
            calls: 0,
            tokens: 0,
            requests: 0,
            hosted,
            reads: None,
        }
    }

    /// This budget with the calls of `tools` counted apart, against `max`, so
    /// neither cap spends the other.
    pub const fn with_reads(mut self, tools: &'static [&'static str], max: usize) -> Self {
        self.reads = Some(Reads {
            tools,
            max,
            calls: 0,
        });
        self
    }

    pub fn observe(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::ToolStart(start) => match &mut self.reads {
                Some(reads) if reads.tools.contains(&&*start.tool) => reads.calls += 1,
                _ => self.calls += 1,
            },
            AgentEvent::CodeProgress(progress) => {
                if let Some(hosted) = &mut self.hosted
                    && hosted.insert((progress.id.clone(), progress.index))
                {
                    self.calls += 1;
                }
            }
            AgentEvent::TurnComplete(turn) => {
                self.tokens += self.fresh_tokens(turn.usage);
                self.requests += 1;
            }
            _ => {}
        }
    }

    fn fresh_tokens(&self, usage: TokenUsage) -> u64 {
        let input = match self.requests {
            0 => 0,
            _ => usage.input + usage.cache_creation,
        };
        input + usage.output
    }

    pub fn overrun(&self) -> Option<Overrun> {
        let reads_over = self
            .reads
            .as_ref()
            .is_some_and(|reads| reads.calls > reads.max);
        if self.calls > self.max_tool_calls || reads_over {
            Some(Overrun::ToolCalls)
        } else if self.tokens > self.max_tokens {
            Some(Overrun::Tokens)
        } else {
            None
        }
    }

    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    /// The calls made so far outside the separately counted tools.
    pub fn calls(&self) -> usize {
        self.calls
    }

    /// The calls `code` snippets made on the host so far, when counted.
    pub fn host_calls(&self) -> usize {
        self.hosted.as_ref().map_or(0, BTreeSet::len)
    }

    /// The calls of the separately counted tools made so far.
    pub fn read_calls(&self) -> usize {
        self.reads.as_ref().map_or(0, |reads| reads.calls)
    }

    /// Whether the run has made every tool call it may, outside the
    /// separately counted tools.
    pub fn calls_spent(&self) -> bool {
        self.calls >= self.max_tool_calls
    }

    /// Whether the run has made every call of the separately counted tools
    /// it may.
    pub fn reads_spent(&self) -> bool {
        self.reads
            .as_ref()
            .is_some_and(|reads| reads.calls >= reads.max)
    }
}

/// Which tool calls a run may still make, shared between whoever counts them
/// and the dispatch that refuses calls once they are spent. The calls of its
/// read tools are spent apart from the rest. One may also hold every call to
/// the session's read roots. A fresh one refuses nothing.
#[derive(Clone, Debug)]
pub struct CallAllowance(Arc<Allowance>);

#[derive(Debug)]
struct Allowance {
    spent: AtomicBool,
    reads_spent: AtomicBool,
    reads: &'static [&'static str],
    refusal: &'static str,
    reads_refusal: &'static str,
    /// Refuses, whatever the permission rules or mode say, a call that
    /// reaches a file outside the session's read roots.
    outside_refusal: Option<&'static str>,
    refused: AtomicUsize,
}

impl Default for CallAllowance {
    fn default() -> Self {
        Self::new(ASIDE_TOOLS_SPENT, &[], ASIDE_TOOLS_SPENT, None)
    }
}

impl CallAllowance {
    /// An allowance that refuses a call with `refusal` once spent, a call of
    /// one of `reads` with `reads_refusal` once those are spent, and, with
    /// `outside_refusal`, any call reaching outside the read roots.
    pub fn new(
        refusal: &'static str,
        reads: &'static [&'static str],
        reads_refusal: &'static str,
        outside_refusal: Option<&'static str>,
    ) -> Self {
        Self(Arc::new(Allowance {
            spent: AtomicBool::new(false),
            reads_spent: AtomicBool::new(false),
            reads,
            refusal,
            reads_refusal,
            outside_refusal,
            refused: AtomicUsize::new(0),
        }))
    }

    /// Why a call reaching outside the read roots is refused, when it is.
    pub fn outside_refusal(&self) -> Option<&'static str> {
        self.0.outside_refusal
    }

    pub fn spend(&self) {
        self.0.spent.store(true, Ordering::Relaxed);
    }

    pub fn spend_reads(&self) {
        self.0.reads_spent.store(true, Ordering::Relaxed);
    }

    /// Whether the calls outside the read tools are spent.
    pub fn is_spent(&self) -> bool {
        self.0.spent.load(Ordering::Relaxed)
    }

    /// Why a call of `tool` is refused, counted as refused, or `None` while
    /// the run may still make it.
    pub fn refusal(&self, tool: &str) -> Option<&'static str> {
        let refusal = match self.0.reads.contains(&tool) {
            true => self
                .0
                .reads_spent
                .load(Ordering::Relaxed)
                .then_some(self.0.reads_refusal),
            false => self.is_spent().then_some(self.0.refusal),
        };
        if refusal.is_some() {
            self.0.refused.fetch_add(1, Ordering::Relaxed);
        }
        refusal
    }

    /// The calls refused so far.
    pub fn refused(&self) -> usize {
        self.0.refused.load(Ordering::Relaxed)
    }
}

/// Where a run's spend goes: an event for the runtime, and the ledger when
/// the runtime keeps none of its own.
#[derive(Clone)]
pub struct SpendFiler {
    pub events: EventSender,
    pub ledger: Option<Ledger>,
}

impl SpendFiler {
    /// Files one request's spend under `purpose`, once.
    pub async fn report(&self, turn: &TurnCompleteEvent, purpose: LedgerPurpose) {
        self.file(spend_event(turn, purpose)).await;
    }

    /// Files `spent`, an [`AgentEvent::ModelUsage`], once: to the runtime,
    /// and to the ledger when the runtime keeps none.
    pub async fn file(&self, spent: AgentEvent) {
        if let Some(ledger) = &self.ledger {
            record_event(ledger, &spent).await;
        }
        self.events.try_send(spent);
    }
}

/// The event that bills `turn` under `purpose` to whoever reads it.
pub fn spend_event(turn: &TurnCompleteEvent, purpose: LedgerPurpose) -> AgentEvent {
    AgentEvent::ModelUsage {
        usage: turn.usage,
        cost: turn.cost,
        billing: turn.billing,
        provider: turn.provider.clone(),
        model: turn.model.clone(),
        purpose,
        provider_account: turn.provider_account.clone(),
    }
}

/// Writes `turn`'s row under `purpose` to the usage ledger, warning when it
/// cannot.
pub async fn record_spend(ledger: &Ledger, turn: &TurnCompleteEvent, purpose: LedgerPurpose) {
    record_event(ledger, &spend_event(turn, purpose)).await;
}

/// Writes `rows` to the usage ledger of `state`, in turn with this process's other writes. Blocks.
pub(crate) fn write_rows(state: &StateDir, rows: &[TurnUsage]) -> Result<(), SessionError> {
    let _turn = LEDGER_WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let ledger = UsageLedger::open(state)?;
    rows.iter().try_for_each(|row| ledger.record(row))
}

/// Writes the row of `spent`, an [`AgentEvent::ModelUsage`], to the usage
/// ledger, warning when it cannot.
pub(crate) async fn record_event(ledger: &Ledger, spent: &AgentEvent) {
    let AgentEvent::ModelUsage { model, purpose, .. } = spent else {
        return;
    };
    let Some(row) = Spend::of(spent).map(|spend| spend.row(&ledger.cwd)) else {
        return;
    };
    let state = ledger.state.clone();
    let written = smol::unblock(move || write_rows(&state, &[row]));
    if let Err(error) = written.await {
        warn!(
            %error,
            %model,
            purpose = purpose.storage_name(),
            "spend not recorded in the usage ledger"
        );
    }
}

/// What one model request cost, as its response tells it: billed to the
/// provider account that served it, whose billing can differ from the model's.
#[derive(Debug, Clone, PartialEq)]
pub struct RequestSpend {
    pub usage: TokenUsage,
    pub cost: Option<f64>,
    pub billing: Billing,
    pub provider_account: Option<String>,
}

impl RequestSpend {
    /// What `response` to a request on `model` cost, at the rates of the
    /// speed it ran at.
    pub fn of(model: &Model, response: &StreamResponse, fast: bool) -> Self {
        Self {
            usage: response.usage,
            cost: model.billed_cost(&response.usage, fast),
            billing: response.billing(model),
            provider_account: response.provider_account_name(),
        }
    }

    /// The [`AgentEvent::ModelUsage`] that files this spend on `model` under
    /// `purpose`.
    pub fn event(&self, model: &Model, purpose: LedgerPurpose) -> AgentEvent {
        AgentEvent::ModelUsage {
            usage: self.usage,
            cost: self.cost,
            billing: self.billing,
            provider: model.provider.to_string(),
            model: model.id.clone(),
            purpose,
            provider_account: self.provider_account.clone(),
        }
    }
}

/// The requests one piece of work made, each billed as its own response was,
/// so a total never files one request under another's billing or account.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RequestSpends(Vec<RequestSpend>);

impl FromIterator<RequestSpend> for RequestSpends {
    fn from_iter<I: IntoIterator<Item = RequestSpend>>(spends: I) -> Self {
        Self(spends.into_iter().collect())
    }
}

impl RequestSpends {
    pub fn push(&mut self, spend: RequestSpend) {
        self.0.push(spend);
    }

    pub fn iter(&self) -> impl Iterator<Item = &RequestSpend> {
        self.0.iter()
    }

    pub fn usage(&self) -> TokenUsage {
        self.iter().fold(TokenUsage::default(), |mut total, spend| {
            total += spend.usage;
            total
        })
    }

    pub fn cost(&self) -> Option<f64> {
        self.iter().fold(None, |mut total, spend| {
            add_cost(&mut total, spend.cost);
            total
        })
    }

    /// The tokens and cost, with what a subscription covered kept apart from
    /// what an API key paid.
    pub fn billed(&self) -> StoredTokenUsage {
        self.iter()
            .fold(StoredTokenUsage::default(), |mut total, spend| {
                total += spend.usage.billed(spend.cost, spend.billing);
                total
            })
    }

    /// Who paid for the last request, which a single figure for all of them
    /// names.
    pub fn last_billing(&self) -> Billing {
        self.0.last().map(|last| last.billing).unwrap_or_default()
    }

    /// The account that served the last request.
    pub fn last_account(&self) -> Option<String> {
        self.0.last().and_then(|last| last.provider_account.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use caudra_providers::Message;
    use caudra_providers::provider_accounts::RoutedProviderAccount;
    use test_case::test_case;

    use super::*;
    use crate::code::output::{CodeCall, CodeProgressEvent};
    use crate::tools::ToolEffect;
    use crate::tools::test_support::{SERVING_ACCOUNT, api_key_account};
    use crate::types::ToolStartEvent;

    const MAX_CALLS: usize = 2;
    const MAX_TOKENS: u64 = 100;
    const UNDER_TOKENS: u64 = 40;
    const OVER_TOKENS: u64 = 70;
    const PAST_CAP: u64 = 150;
    const CODE_CALL: &str = "code-1";
    const READ_TOOL: &str = "file_read";
    const OTHER_TOOL: &str = "memory";
    const READS: &[&str] = &[READ_TOOL];
    const REFUSAL: &str = "calls spent";
    const READS_REFUSAL: &str = "reads spent";
    const SUBSCRIPTION_PROVIDER: &str = "anthropic";
    const SUBSCRIPTION_SPEC: &str = "anthropic/claude-sonnet-4-20250514";

    fn usage(input: u64, output: u64) -> TokenUsage {
        TokenUsage {
            input,
            output,
            ..TokenUsage::default()
        }
    }

    fn written(cache_creation: u64) -> TokenUsage {
        TokenUsage {
            cache_creation,
            ..TokenUsage::default()
        }
    }

    fn read(cache_read: u64) -> TokenUsage {
        TokenUsage {
            cache_read,
            ..TokenUsage::default()
        }
    }

    fn turn(usage: TokenUsage) -> AgentEvent {
        AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
            message: Message::default(),
            usage,
            model: String::new(),
            provider: String::new(),
            purpose: LedgerPurpose::Chat,
            interrupted: false,
            cost: None,
            billing: Billing::Api,
            provider_account: None,
            context_size: None,
            context_window: 0,
        }))
    }

    fn tool_start() -> AgentEvent {
        tool_start_of(OTHER_TOOL)
    }

    fn tool_start_of(tool: &str) -> AgentEvent {
        AgentEvent::ToolStart(Box::new(ToolStartEvent {
            id: String::new(),
            tool: Arc::from(tool),
            effect: ToolEffect::ReadOnly,
            summary: String::new(),
            render_header: None,
            annotation: None,
            input: None,
            raw_input: None,
            output: None,
            early: false,
        }))
    }

    fn host_call(index: usize) -> AgentEvent {
        AgentEvent::CodeProgress(Box::new(CodeProgressEvent {
            id: CODE_CALL.to_owned(),
            index,
            call: CodeCall::default(),
        }))
    }

    #[test_case(vec![tool_start(), tool_start()], None ; "at_the_call_cap")]
    #[test_case(vec![tool_start(), tool_start(), tool_start()], Some(Overrun::ToolCalls) ; "past_the_call_cap")]
    #[test_case(vec![turn(usage(UNDER_TOKENS, UNDER_TOKENS))], None ; "under_the_token_cap")]
    #[test_case(vec![turn(usage(PAST_CAP, 0))], None ; "the_first_prompt_is_free")]
    #[test_case(vec![turn(written(PAST_CAP))], None ; "the_first_prompt_written_to_the_cache_is_free")]
    #[test_case(vec![turn(usage(0, PAST_CAP))], Some(Overrun::Tokens) ; "the_first_output_counts")]
    #[test_case(vec![turn(usage(0, 0)), turn(usage(UNDER_TOKENS, 0)), turn(usage(OVER_TOKENS, 0))], Some(Overrun::Tokens) ; "past_the_token_cap_over_turns")]
    #[test_case(vec![turn(usage(0, 0)), turn(written(PAST_CAP))], Some(Overrun::Tokens) ; "a_later_cache_write_counts")]
    #[test_case(vec![turn(usage(0, 0)), turn(read(PAST_CAP))], None ; "a_cache_read_never_counts")]
    fn a_budget_reports_the_cap_a_run_went_past(
        events: Vec<AgentEvent>,
        expected: Option<Overrun>,
    ) {
        let mut budget = RunBudget::new(MAX_CALLS, MAX_TOKENS);
        for event in &events {
            budget.observe(event);
        }
        assert_eq!(budget.overrun(), expected);
    }

    #[test_case(RunBudget::new(MAX_CALLS, MAX_TOKENS), None ; "not_counted")]
    #[test_case(RunBudget::counting_host_calls(MAX_CALLS, MAX_TOKENS), Some(Overrun::ToolCalls) ; "counted_once_each")]
    fn host_calls_of_a_code_call(mut budget: RunBudget, expected: Option<Overrun>) {
        for event in [tool_start(), host_call(0), host_call(0), host_call(1)] {
            budget.observe(&event);
        }
        assert_eq!(budget.overrun(), expected);
    }

    #[test_case(&[READ_TOOL, READ_TOOL], true, false ; "reads_spend_only_reads")]
    #[test_case(&[OTHER_TOOL, OTHER_TOOL], false, true ; "other_calls_spend_only_calls")]
    fn reads_are_counted_apart(tools: &[&str], reads_spent: bool, calls_spent: bool) {
        let mut budget = RunBudget::new(MAX_CALLS, MAX_TOKENS).with_reads(READS, MAX_CALLS);
        for tool in tools {
            budget.observe(&tool_start_of(tool));
        }
        assert_eq!(
            (budget.reads_spent(), budget.calls_spent(), budget.overrun()),
            (reads_spent, calls_spent, None)
        );
    }

    #[test_case(false, false, None, None ; "fresh")]
    #[test_case(true, false, None, Some(REFUSAL) ; "calls_spent")]
    #[test_case(false, true, Some(READS_REFUSAL), None ; "reads_spent")]
    fn an_allowance_refuses_each_kind_apart(
        spend: bool,
        spend_reads: bool,
        read: Option<&str>,
        other: Option<&str>,
    ) {
        let allowance = CallAllowance::new(REFUSAL, READS, READS_REFUSAL, None);
        if spend {
            allowance.spend();
        }
        if spend_reads {
            allowance.spend_reads();
        }
        assert_eq!(
            (allowance.refusal(READ_TOOL), allowance.refusal(OTHER_TOOL)),
            (read, other)
        );
        assert_eq!(
            allowance.refused(),
            usize::from(read.is_some()) + usize::from(other.is_some())
        );
    }

    fn subscription_model() -> Model {
        let mut model = Model::from_spec(SUBSCRIPTION_SPEC).unwrap();
        model.billing = Billing::Subscription;
        model
    }

    fn served(account: Option<RoutedProviderAccount>) -> StreamResponse {
        StreamResponse {
            usage: usage(UNDER_TOKENS, UNDER_TOKENS),
            provider_account: account,
            ..StreamResponse::default()
        }
    }

    #[test_case(Some(api_key_account(SUBSCRIPTION_PROVIDER)), Billing::Api, Some(SERVING_ACCOUNT) ; "an_api_key_account_bills_the_api")]
    #[test_case(None, Billing::Subscription, None ; "unrouted_keeps_the_model_billing")]
    fn a_request_is_billed_as_the_account_that_served_it(
        account: Option<RoutedProviderAccount>,
        billing: Billing,
        provider_account: Option<&str>,
    ) {
        let model = subscription_model();
        let spend = RequestSpend::of(&model, &served(account), false);
        assert_eq!(spend.billing, billing);
        assert_eq!(spend.provider_account.as_deref(), provider_account);
        let AgentEvent::ModelUsage {
            billing: filed_billing,
            provider_account: filed_account,
            purpose,
            ..
        } = spend.event(&model, LedgerPurpose::Title)
        else {
            panic!("a spend files as model usage");
        };
        assert_eq!(
            (filed_billing, filed_account.as_deref(), purpose),
            (billing, provider_account, LedgerPurpose::Title)
        );
    }

    /// Requests served by an API key and by a subscription keep their spend
    /// apart, and the totals name the last request's account.
    #[test]
    fn requests_keep_each_billing_apart() {
        let model = subscription_model();
        let unrouted = RequestSpend::of(&model, &served(None), false);
        let routed = RequestSpend::of(
            &model,
            &served(Some(api_key_account(SUBSCRIPTION_PROVIDER))),
            false,
        );
        let spends = RequestSpends::from_iter([unrouted.clone(), routed.clone()]);
        let billed = spends.billed();
        assert_eq!(spends.usage(), usage(2 * UNDER_TOKENS, 2 * UNDER_TOKENS));
        assert_eq!(
            (billed.cost, billed.subscription_cost),
            (routed.cost, unrouted.cost)
        );
        assert_eq!(spends.last_billing(), Billing::Api);
        assert_eq!(spends.last_account().as_deref(), Some(SERVING_ACCOUNT));
    }
}
