//! What every front end writes into a session's record: the one merge of a
//! producer's history into the stored graph, the meta the session's runtime
//! keeps, the spend and tool ledger rows its events add, and what they used
//! that a limit can name.

use caudra_browser::tabs::normalize_url;
use caudra_config::limits::{Blocked, LevelOwner, LimitPart, Refusal};
use caudra_providers::{
    Billing, HistoryItem, HistoryProjectionError, TokenUsage, merge_history_items,
    validate_history_items,
};
use caudra_storage::endpoint_usage::UsageClass;
use caudra_storage::id::SpaceId;
use caudra_storage::sessions::{ItemUse, SessionMeta, StoredMode};
use caudra_storage::spaces::limits::{BLOCKED, CHANGES_ONLY_IN_PROJECTS, READ_ONLY_COMMANDS};
use caudra_storage::tool_ledger::{ToolCall, ToolOutcome};
use caudra_storage::usage_ledger::{LedgerPurpose, TurnUsage};
use serde_json::Value;
use url::Url;

use crate::code::names::BROWSER_MODULE;
use crate::code::output::{CodeCall, CodeCallStatus};
use crate::hooks::frontend::saved_controls;
use crate::hooks::handle::HookHandle;
use crate::prompt::profile::BUILTIN_PROFILE_NAME;
use crate::spaces::activity::{READING_COMMAND, REFUSED_CHANGE, REFUSED_COMMAND};
use crate::tools::WEBFETCH_TOOL_NAME;
use crate::{AgentEvent, GoalHandle, HistorySnapshot, StoredSession, ToolDoneEvent, ToolOutput};

/// Where the card of a fetched page keeps the address asked for, and the one a
/// redirect led to.
const FETCHED_URLS: [&str; 2] = ["url", "finalUrl"];
/// The calls of the browser that load an address of the agent's choice, and
/// where each names it.
const BROWSER_LOADS: [&str; 2] = ["open", "navigate"];
const BROWSER_URL: &str = "url";

/// A session's stored record as a front end brings it up to date before a
/// save. Both front ends merge their producer's history and keep their
/// runtime's meta through it, so a session saves alike whichever runs it.
pub struct SessionRecord<'a> {
    session: &'a StoredSession,
}

/// What a producer's history changes in the stored graph, worked out before
/// the session is touched, so a front end sharing the session copies it only
/// when there is a change.
#[must_use = "a merge changes nothing until it is applied"]
pub enum HistoryMerge {
    /// The producer only appended past the first `known` items.
    Append { known: usize },
    /// The whole graph, the producer's items merged in.
    Replace(Vec<HistoryItem>),
}

impl<'a> SessionRecord<'a> {
    pub fn new(session: &'a StoredSession) -> Self {
        Self { session }
    }

    /// How `snapshot` joins the stored graph; `None` when it changes nothing.
    /// `known`, from a caller that knows the producer only appended since the
    /// last merge, counts the items of `snapshot` the record already holds as
    /// that merge left them, sparing the clone, the graph walk and the deep
    /// compares of everything stored, which grow with the session rather than
    /// with the context window.
    pub fn merge(
        &self,
        snapshot: &HistorySnapshot,
        known: Option<usize>,
    ) -> Result<Option<HistoryMerge>, HistoryProjectionError> {
        if let Some(known) = known {
            validate_history_items(&snapshot.messages)?;
            return Ok(Some(HistoryMerge::Append { known }));
        }
        let mut merged = self.session.messages().to_vec();
        merge_history_items(&mut merged, &snapshot.archived, &snapshot.messages)?;
        Ok((merged.as_slice() != self.session.messages()).then_some(HistoryMerge::Replace(merged)))
    }

    /// Writes into `meta` what the session's runtime keeps there: its goal,
    /// and its hook controls while a booted runtime serves it. Without
    /// one, the stored controls stay as they are.
    pub fn keep_runtime(meta: &mut SessionMeta, goal: &GoalHandle, hooks: Option<&HookHandle>) {
        let goal = goal.stored();
        meta.active_goal = goal.active;
        meta.goal_result = goal.result;
        meta.goal_continuation_limit = goal.continuation_limit;
        meta.goal_log = goal.log;
        if let Some(hooks) = hooks.filter(|hooks| hooks.is_booted()) {
            meta.hooks = Some(saved_controls(hooks));
        }
    }
}

/// Whether `session` holds anything worth a record of its own: a tab keeps the record only
/// while this holds, and the TUI's shutdown report reuses it to say which tabs were saved, so
/// the report and the disk can never disagree.
pub fn session_has_content(session: &StoredSession, default_mode: StoredMode) -> bool {
    let meta = &session.meta;
    !session.messages().is_empty()
        || meta.input_draft.is_some()
        || !meta.input_draft_images.is_empty()
        || !meta.queued_messages.is_empty()
        || !meta.held_queued_messages.is_empty()
        || !meta.unsent_subagent_messages.is_empty()
        || meta.active_goal.is_some()
        || meta.goal_result.is_some()
        || meta.pending_revert.is_some()
        || !meta.structured_permission_rules.is_empty()
        || meta
            .system_prompt_profile
            .as_deref()
            .is_some_and(|profile| profile != BUILTIN_PROFILE_NAME)
        // A new session opens in `default_mode`, so only leaving it is a
        // choice worth keeping an otherwise empty session for.
        || meta.mode.is_some_and(|mode| mode != default_mode)
        // A name, a subscription, or a group membership is how peers and scripts
        // reach the session, so it is worth keeping before the first message. An
        // inbound policy is not.
        || meta.peer_controls.as_ref().is_some_and(|controls| {
            controls.handle.is_some()
                || !controls.topics.is_empty()
                || controls.broadcasts
                || !controls.groups.is_empty()
        })
        // An armed schedule fires in a session nobody has typed in yet.
        || meta
            .hooks
            .as_ref()
            .is_some_and(|controls| !controls.armed.is_empty())
        // Engaging autopilot is a choice, and its log needs the session's row.
        // An engagement that ended keeps nothing on its own.
        || meta.autopilot.as_ref().is_some_and(|stored| stored.engaged)
}

impl HistoryMerge {
    pub fn apply(self, session: &mut StoredSession, snapshot: &HistorySnapshot) {
        match self {
            Self::Append { known } => session.append_history(snapshot, known),
            Self::Replace(merged) => session.merge_history(snapshot, merged),
        }
        session.update_title_if_default();
    }
}

/// Who answered a request and what it cost, before it becomes a ledger row.
pub struct Spend<'a> {
    pub provider: &'a str,
    pub provider_account: Option<&'a str>,
    pub model: &'a str,
    pub purpose: LedgerPurpose,
    pub usage: TokenUsage,
    pub cost: Option<f64>,
    pub billing: Billing,
}

impl<'a> Spend<'a> {
    /// What `event` spent, or `None` when it reports no request, such as a
    /// turn interrupted before its provider reported any usage. A completed
    /// request always counts, even without token counts, as an endpoint that
    /// reports none or a subscription image answers. A goal check's requests
    /// each come as their own [`AgentEvent::ModelUsage`], so its verdict
    /// events, which total them for display, spend nothing here.
    pub fn of(event: &'a AgentEvent) -> Option<Self> {
        match event {
            AgentEvent::TurnComplete(turn) => {
                if turn.interrupted && spent_nothing(turn.usage, turn.cost) {
                    return None;
                }
                Some(Self {
                    provider: &turn.provider,
                    provider_account: turn.provider_account.as_deref(),
                    model: &turn.model,
                    purpose: turn.purpose,
                    usage: turn.usage,
                    cost: turn.cost,
                    billing: turn.billing,
                })
            }
            AgentEvent::ModelUsage {
                usage,
                cost,
                billing,
                provider,
                model,
                purpose,
                provider_account,
            } => Some(Self {
                provider,
                provider_account: provider_account.as_deref(),
                model,
                purpose: *purpose,
                usage: *usage,
                cost: *cost,
                billing: *billing,
            }),
            AgentEvent::SessionTitle {
                usage,
                cost,
                billing,
                model,
                provider,
                provider_account,
                ..
            } => Some(Self {
                provider,
                provider_account: provider_account.as_deref(),
                model,
                purpose: LedgerPurpose::Title,
                usage: *usage,
                cost: *cost,
                billing: *billing,
            }),
            _ => None,
        }
    }

    /// Files the spend in `session`'s per-model and per-purpose breakdowns, which `/usage`
    /// answers from, and the provider account that served it. A named endpoint has none.
    pub fn file_in(&self, session: &mut StoredSession) {
        session.add_model_usage(
            &usage_key(self.provider, self.model),
            self.purpose,
            self.usage.billed(self.cost, self.billing),
        );
        if let Some(name) = self.provider_account
            && UsageClass::of(self.provider).is_none()
        {
            let account = format!("{}:{name}", self.provider);
            file_use(session, LimitPart::ProviderAccount.path(), &account, None);
        }
    }

    /// The spend ledger's row, or `None` for a purpose its maker records at
    /// the source.
    pub fn ledger_row(&self, cwd: &str) -> Option<TurnUsage> {
        (!self.purpose.ledgered_at_source()).then(|| self.row(cwd))
    }

    /// The row this spend makes in the ledger, whoever writes it.
    pub fn row(&self, cwd: &str) -> TurnUsage {
        TurnUsage {
            provider: self.provider.to_owned(),
            provider_account: self.provider_account.unwrap_or_default().to_owned(),
            model: self.model.to_owned(),
            cwd: cwd.to_owned(),
            purpose: self.purpose,
            input: self.usage.input,
            output: self.usage.output,
            cache_creation: self.usage.cache_creation,
            cache_read: self.usage.cache_read,
            cost: self.cost,
            subscription: self.billing.is_subscription(),
        }
    }
}

fn spent_nothing(usage: TokenUsage, cost: Option<f64>) -> bool {
    usage.context_tokens() == 0 && cost.is_none_or(|cost| cost == 0.0)
}

/// The key `/usage` groups a session's spend under: always the full spec, so a
/// row names whoever served it even after the conversation moves to another
/// provider, and two providers serving the same model id stay apart. The modal
/// is what drops the prefix when it matches the session's own provider, so the
/// common case still reads as the model alone.
fn usage_key(provider: &str, model: &str) -> String {
    format!("{provider}/{model}")
}

/// Files one finished call in the session's own tool breakdown, so `/tools` can still answer
/// for the session after a resume.
pub fn file_tool_call(session: &mut StoredSession, call: &ToolCall) {
    session.add_tool_usage(
        &call.tool,
        &call.source,
        call.outcome,
        call.duration_ms,
        call.tokens,
    );
}

/// Files the websites and connections that one finished call and the calls it
/// carried used, and what a space refused of them. The tools themselves are
/// [`file_tool_call`]'s.
pub fn file_uses(session: &mut StoredSession, done: &ToolDoneEvent) {
    if let ToolOutput::Batch { entries, .. } = &done.output {
        for entry in entries {
            if let Some(output) = &entry.output {
                file_output(session, &entry.tool, entry.accounting.outcome, output);
            }
        }
    }
    file_output(session, &done.tool, done.accounting.outcome, &done.output);
}

fn file_output(
    session: &mut StoredSession,
    tool: &str,
    outcome: Option<ToolOutcome>,
    output: &ToolOutput,
) {
    if let Some(refusal) = output.refusal() {
        file_refusal(session, &refusal);
    }
    if tool == WEBFETCH_TOOL_NAME
        && outcome == Some(ToolOutcome::Ok)
        && let Some(page) = output.state()
    {
        for url in FETCHED_URLS
            .iter()
            .filter_map(|field| page.get(field)?.as_str())
        {
            file_website(session, url);
        }
    }
    if let ToolOutput::Code(run) = output {
        for call in &run.calls {
            file_code_call(session, call);
        }
    }
}

fn file_code_call(session: &mut StoredSession, call: &CodeCall) {
    if let Some(refusal) = &call.refusal {
        file_refusal(session, refusal);
    }
    if call.status != CodeCallStatus::Success {
        return;
    }
    if let Some(connection) = &call.connection {
        file_use(session, LimitPart::Connection.path(), connection, None);
    }
    if call.server == BROWSER_MODULE
        && BROWSER_LOADS.contains(&call.tool.as_str())
        && let Some(url) = call.input.get(BROWSER_URL).and_then(Value::as_str)
    {
        file_website(session, &normalize_url(url));
    }
}

fn file_website(session: &mut StoredSession, url: &str) {
    if let Ok(url) = Url::parse(url)
        && let Some(host) = url.host_str()
    {
        file_use(session, LimitPart::Website.path(), host, None);
    }
}

/// Files an item or a call that a space blocks by name, a command that does more
/// than read, or a change outside its projects. A pause, a budget and the limits
/// of a task or an agent are none of these.
pub fn file_refusal(session: &mut StoredSession, refusal: &Refusal) {
    let (kind, item, by): (_, &str, _) = match refusal {
        Refusal::Blocked(Blocked { part, item, by, .. }) => (part.path(), item, by),
        Refusal::BlockedCall { call, by } => (BLOCKED, &call.to_string(), by),
        Refusal::NotReadOnly { by } => (READ_ONLY_COMMANDS, REFUSED_COMMAND, by),
        Refusal::OutsideProjects { by } => (CHANGES_ONLY_IN_PROJECTS, REFUSED_CHANGE, by),
        _ => return,
    };
    let LevelOwner::Space { id, .. } = by else {
        return;
    };
    file_use(session, kind, item, Some(*id));
    if let Refusal::Blocked(Blocked { reads: true, .. }) = refusal {
        file_use(session, READ_ONLY_COMMANDS, READING_COMMAND, Some(*id));
    }
}

fn file_use(session: &mut StoredSession, kind: &str, item: &str, blocked_by: Option<SpaceId>) {
    session.add_use(ItemUse {
        kind: kind.to_owned(),
        item: item.to_owned(),
        blocked_by,
    });
}

/// The spend ledger's row for `event`, or `None` when it spent nothing the
/// ledger keeps here: no spend, or a purpose its maker records at the source.
pub fn turn_usage(event: &AgentEvent, cwd: &str) -> Option<TurnUsage> {
    Spend::of(event)?.ledger_row(cwd)
}

/// The tool ledger's rows for one finished call. Each child a batch ran is a
/// call of its own and takes its share of the tokens the model read of the
/// whole answer, the batch keeping the remainder, so the rows still add up to
/// what the context window was charged. A code run's own calls follow it.
/// A call with no source never reached the dispatch site that fills it in,
/// such as a synthetic cancellation, so it has no rows: a zero would invent
/// activity. One without an outcome went on in the background and counts as ok.
pub fn tool_calls(done: &ToolDoneEvent, cwd: &str) -> Vec<ToolCall> {
    let Some(source) = &done.accounting.source else {
        return Vec::new();
    };
    let mut calls = Vec::new();
    let mut tokens = done.accounting.model_tokens;
    if let ToolOutput::Batch { entries, .. } = &done.output {
        for entry in entries {
            let accounting = &entry.accounting;
            let Some(source) = &accounting.source else {
                continue;
            };
            let child_tokens = accounting.model_tokens.min(tokens);
            tokens -= child_tokens;
            calls.push(ToolCall {
                tool: entry.tool.clone(),
                source: source.to_string(),
                cwd: cwd.to_owned(),
                outcome: accounting.outcome.unwrap_or(ToolOutcome::Ok),
                duration_ms: accounting.duration_ms,
                tokens: child_tokens,
            });
            if let Some(output) = &entry.output {
                code_calls(output, cwd, &mut calls);
            }
        }
    }
    calls.push(ToolCall {
        tool: done.tool.to_string(),
        source: source.to_string(),
        cwd: cwd.to_owned(),
        outcome: done.accounting.outcome.unwrap_or(ToolOutcome::Ok),
        duration_ms: done.accounting.duration_ms,
        tokens,
    });
    code_calls(&done.output, cwd, &mut calls);
    calls
}

fn code_calls(output: &ToolOutput, cwd: &str, calls: &mut Vec<ToolCall>) {
    let ToolOutput::Code(run) = output else {
        return;
    };
    calls.extend(run.calls.iter().map(|call| {
        let (tool, source) = call.ledger_name();
        ToolCall {
            tool,
            source,
            cwd: cwd.to_owned(),
            outcome: call.ledger_outcome(),
            duration_ms: call.duration_ms,
            tokens: 0,
        }
    }));
}

#[cfg(test)]
mod tests {
    use caudra_config::limits::{Blocked, LevelOwner, LimitPart, Refusal};
    use caudra_providers::{Billing, Message, TokenUsage};
    use caudra_storage::goal_log::GoalEvaluationOutcome;
    use caudra_storage::id::SpaceId;
    use caudra_storage::spaces::GENERAL;
    use caudra_storage::spaces::limits::{
        BLOCKED, BlockedCall, CHANGES_ONLY_IN_PROJECTS, READ_ONLY_COMMANDS,
    };
    use caudra_storage::tool_ledger::ToolOutcome;
    use caudra_storage::usage_ledger::LedgerPurpose;
    use serde_json::json;
    use test_case::test_case;

    use super::{BROWSER_LOADS, Spend, file_uses, usage_key};
    use crate::code::gateway::guard_name;
    use crate::code::names::{BROWSER_MODULE, INTEGRATIONS_MODULE};
    use crate::code::output::{CodeCall, CodeCallStatus, CodeOutput};
    use crate::spaces::activity::{READING_COMMAND, REFUSED_CHANGE, REFUSED_COMMAND};
    use crate::spaces::tool_names;
    use crate::tools::{
        BATCH_TOOL_NAME, CODE_TOOL_NAME, SHELL_TOOL_NAME, ToolEffect, WEBFETCH_TOOL_NAME,
    };
    use crate::types::{
        BatchToolEntry, BatchToolStatus, TextOutput, ToolAccounting, TurnCompleteEvent,
    };
    use crate::{AgentEvent, GoalVerdict, StoredSession, ToolDoneEvent, ToolOutput};

    const PAGE: &str = "docs.rs";
    const REDIRECTED: &str = "serde.rs";
    const CONNECTION: &str = "github:alice on github.com";
    const PUSHES: &str = "git push *";
    const CWD: &str = "/home/dev/caudra";
    const SERVING_PROVIDER: &str = "openai";
    const MODEL: &str = "gpt-5";
    const ACCOUNT: &str = "work-api";
    const COST: f64 = 0.125;
    const SPENT: TokenUsage = TokenUsage {
        input: 400,
        output: 90,
        cache_creation: 0,
        cache_read: 0,
        reasoning: 0,
    };

    fn model_usage(usage: TokenUsage, cost: Option<f64>) -> AgentEvent {
        AgentEvent::ModelUsage {
            usage,
            cost,
            billing: Billing::Api,
            provider: SERVING_PROVIDER.into(),
            model: MODEL.into(),
            purpose: LedgerPurpose::Compaction,
            provider_account: Some(ACCOUNT.into()),
        }
    }

    fn title(usage: TokenUsage, cost: Option<f64>) -> AgentEvent {
        AgentEvent::SessionTitle {
            title: None,
            usage,
            cost,
            billing: Billing::Api,
            model: MODEL.into(),
            provider: SERVING_PROVIDER.into(),
            provider_account: Some(ACCOUNT.into()),
        }
    }

    fn evaluation(usage: TokenUsage, cost: Option<f64>) -> AgentEvent {
        AgentEvent::GoalEvaluation {
            seq: 1,
            goal: 1,
            started_at_ms: 0,
            at_ms: 0,
            verdict: GoalVerdict::NotMet,
            reason: String::new(),
            evaluation: 1,
            applied: true,
            outcome: GoalEvaluationOutcome::Applied,
            usage,
            cost,
            billing: Billing::Api,
            model: MODEL.into(),
            provider_account: Some(ACCOUNT.into()),
        }
    }

    fn evaluation_failed(usage: TokenUsage, cost: Option<f64>) -> AgentEvent {
        AgentEvent::GoalEvaluationFailed {
            seq: 1,
            goal: 1,
            started_at_ms: 0,
            at_ms: 0,
            evaluation: 1,
            message: String::new(),
            applied: true,
            usage,
            cost,
            billing: Billing::Api,
            model: MODEL.into(),
            provider_account: Some(ACCOUNT.into()),
        }
    }

    #[test_case(completed_turn, LedgerPurpose::Chat ; "turn_complete")]
    #[test_case(model_usage, LedgerPurpose::Compaction ; "model_usage")]
    #[test_case(title, LedgerPurpose::Title ; "session_title")]
    fn every_spend_event_ledgers_the_account_that_served_it(
        event: fn(TokenUsage, Option<f64>) -> AgentEvent,
        purpose: LedgerPurpose,
    ) {
        let spent = event(SPENT, Some(COST));
        let row = Spend::of(&spent)
            .and_then(|spend| spend.ledger_row(CWD))
            .expect("a request that spent writes a row");
        assert_eq!(row.provider_account, ACCOUNT);
        assert_eq!(row.provider, SERVING_PROVIDER);
        assert_eq!(row.model, MODEL);
        assert_eq!(row.purpose, purpose);
        assert_eq!(row.input, SPENT.input);
        assert_eq!(row.cost, Some(COST));
        assert!(!row.subscription);
    }

    fn turn(usage: TokenUsage, cost: Option<f64>, interrupted: bool) -> AgentEvent {
        AgentEvent::TurnComplete(Box::new(TurnCompleteEvent {
            message: Message::default(),
            usage,
            model: MODEL.into(),
            provider: SERVING_PROVIDER.into(),
            purpose: LedgerPurpose::Chat,
            interrupted,
            cost,
            billing: Billing::Api,
            provider_account: Some(ACCOUNT.into()),
            context_size: None,
            context_window: 0,
        }))
    }

    fn completed_turn(usage: TokenUsage, cost: Option<f64>) -> AgentEvent {
        turn(usage, cost, false)
    }

    fn interrupted_turn(usage: TokenUsage, cost: Option<f64>) -> AgentEvent {
        turn(usage, cost, true)
    }

    fn subscription_image(usage: TokenUsage, cost: Option<f64>) -> AgentEvent {
        AgentEvent::ModelUsage {
            usage,
            cost,
            billing: Billing::Subscription,
            provider: SERVING_PROVIDER.into(),
            model: MODEL.into(),
            purpose: LedgerPurpose::Image,
            provider_account: Some(ACCOUNT.into()),
        }
    }

    #[test_case(completed_turn, None ; "completed_unpriced_turn")]
    #[test_case(subscription_image, None ; "subscription_image")]
    #[test_case(model_usage, Some(0.0) ; "free_side_request")]
    fn a_request_without_token_counts_still_ledgers(
        event: fn(TokenUsage, Option<f64>) -> AgentEvent,
        cost: Option<f64>,
    ) {
        let spent = event(TokenUsage::default(), cost);
        let row = Spend::of(&spent).and_then(|spend| spend.ledger_row(CWD));
        assert!(row.is_some_and(|row| row.provider_account == ACCOUNT));
    }

    #[test_case(interrupted_turn, None ; "interrupted_unpriced_turn")]
    #[test_case(interrupted_turn, Some(0.0) ; "interrupted_priced_turn")]
    fn a_turn_interrupted_before_any_usage_writes_no_row(
        event: fn(TokenUsage, Option<f64>) -> AgentEvent,
        cost: Option<f64>,
    ) {
        let spent = event(TokenUsage::default(), cost);
        assert!(Spend::of(&spent).is_none());
    }

    /// A goal check's requests each ledger as their own `ModelUsage`, so the
    /// verdict that totals them must not add a second row.
    #[test_case(evaluation ; "goal_evaluation")]
    #[test_case(evaluation_failed ; "goal_evaluation_failed")]
    fn a_goal_verdict_spends_nothing_of_its_own(event: fn(TokenUsage, Option<f64>) -> AgentEvent) {
        let spent = event(SPENT, Some(COST));
        assert!(Spend::of(&spent).is_none());
    }

    #[test_case("anthropic", "claude-haiku", "anthropic/claude-haiku" ; "own_provider_is_still_named")]
    #[test_case("openrouter", "vendor/model", "openrouter/vendor/model" ; "a_nested_model_id_gains_one_prefix")]
    fn the_session_usage_key_always_names_its_provider(
        provider: &str,
        model: &str,
        expected: &str,
    ) {
        assert_eq!(usage_key(provider, model), expected);
    }

    fn done(tool: &str, output: ToolOutput, outcome: ToolOutcome) -> ToolDoneEvent {
        ToolDoneEvent {
            output,
            is_error: outcome != ToolOutcome::Ok,
            accounting: ToolAccounting {
                outcome: Some(outcome),
                ..ToolAccounting::default()
            },
            ..ToolDoneEvent::success(String::new(), tool.into(), String::new())
        }
    }

    fn fetched(outcome: ToolOutcome) -> ToolDoneEvent {
        let page = json!({
            "url": format!("https://{PAGE}/serde"),
            "finalUrl": format!("https://{REDIRECTED}/"),
        });
        let output = ToolOutput::Markdown(TextOutput {
            state: Some(page),
            ..TextOutput::from(String::new())
        });
        done(WEBFETCH_TOOL_NAME, output, outcome)
    }

    fn ran(call: CodeCall) -> ToolDoneEvent {
        let output = ToolOutput::Code(CodeOutput {
            calls: vec![call],
            ..CodeOutput::default()
        });
        done(CODE_TOOL_NAME, output, ToolOutcome::Ok)
    }

    fn loaded(tool: &str, status: CodeCallStatus) -> ToolDoneEvent {
        ran(CodeCall {
            server: BROWSER_MODULE.into(),
            tool: tool.into(),
            status,
            input: json!({"url": format!("{PAGE}/serde")}),
            ..CodeCall::default()
        })
    }

    fn requested(status: CodeCallStatus) -> ToolDoneEvent {
        ran(CodeCall {
            server: INTEGRATIONS_MODULE.into(),
            status,
            connection: Some(CONNECTION.into()),
            ..CodeCall::default()
        })
    }

    fn batched(child: ToolDoneEvent) -> ToolDoneEvent {
        let entry = BatchToolEntry {
            tool: child.tool.to_string(),
            effect: ToolEffect::Unknown,
            summary: String::new(),
            status: BatchToolStatus::Success,
            input: None,
            raw_input: None,
            output: Some(child.output),
            annotation: None,
            model_suffix: None,
            refused: false,
            accounting: child.accounting,
            provenance: None,
            revised: false,
        };
        let output = ToolOutput::Batch {
            entries: vec![entry],
            text: String::new(),
        };
        done(BATCH_TOOL_NAME, output, ToolOutcome::Ok)
    }

    fn filed(session: &StoredSession) -> Vec<(&str, &str, Option<SpaceId>)> {
        let uses = session.uses().iter();
        uses.map(|used| (used.kind.as_str(), used.item.as_str(), used.blocked_by))
            .collect()
    }

    #[test_case(fetched(ToolOutcome::Ok), LimitPart::Website, &[PAGE, REDIRECTED]; "a_page_and_where_it_led")]
    #[test_case(loaded("open", CodeCallStatus::Success), LimitPart::Website, &[PAGE]; "a_page_opened_in_the_browser")]
    #[test_case(loaded("navigate", CodeCallStatus::Success), LimitPart::Website, &[PAGE]; "a_page_the_browser_went_to")]
    #[test_case(requested(CodeCallStatus::Success), LimitPart::Connection, &[CONNECTION]; "a_connection")]
    #[test_case(batched(fetched(ToolOutcome::Ok)), LimitPart::Website, &[PAGE, REDIRECTED]; "a_child_of_a_batch")]
    #[test_case(batched(requested(CodeCallStatus::Success)), LimitPart::Connection, &[CONNECTION]; "a_call_of_a_snippet_in_a_batch")]
    #[test_case(fetched(ToolOutcome::Other), LimitPart::Website, &[]; "a_page_that_failed")]
    #[test_case(batched(fetched(ToolOutcome::Other)), LimitPart::Website, &[]; "a_child_that_failed")]
    #[test_case(loaded("open", CodeCallStatus::Error), LimitPart::Website, &[]; "a_page_the_browser_did_not_open")]
    #[test_case(requested(CodeCallStatus::Error), LimitPart::Connection, &[]; "a_connection_that_failed")]
    fn a_finished_call_files_what_it_used(done: ToolDoneEvent, part: LimitPart, items: &[&str]) {
        let mut session = StoredSession::new(MODEL, CWD);
        file_uses(&mut session, &done);
        let used: Vec<_> = items
            .iter()
            .map(|item| (part.path(), *item, None))
            .collect();
        assert_eq!(filed(&session), used);
    }

    #[test]
    fn the_browser_has_the_calls_that_load_a_page() {
        let calls: Vec<_> = tool_names().collect();
        for load in BROWSER_LOADS {
            let load = guard_name(BROWSER_MODULE, BROWSER_MODULE, load);
            assert!(calls.contains(&load), "{load}");
        }
    }

    fn space() -> LevelOwner {
        LevelOwner::Space {
            id: GENERAL,
            name: "General".into(),
        }
    }

    fn blocked(by: LevelOwner) -> Refusal {
        Refusal::Blocked(Blocked {
            part: LimitPart::Website,
            item: PAGE.into(),
            by,
            reads: false,
        })
    }

    fn blocked_read() -> Refusal {
        Refusal::Blocked(Blocked {
            part: LimitPart::Tool,
            item: SHELL_TOOL_NAME.into(),
            by: space(),
            reads: true,
        })
    }

    fn blocked_push(by: LevelOwner) -> Refusal {
        Refusal::BlockedCall {
            call: BlockedCall {
                tool: SHELL_TOOL_NAME.into(),
                scope: PUSHES.into(),
            },
            by,
        }
    }

    #[test_case(blocked(space()), &[(LimitPart::Website.path(), PAGE)]; "an_item_a_space_blocks")]
    #[test_case(blocked_read(), &[(READ_ONLY_COMMANDS, READING_COMMAND), (LimitPart::Tool.path(), SHELL_TOOL_NAME)]; "a_command_that_reads")]
    #[test_case(blocked_push(space()), &[(BLOCKED, "shell git push *")]; "a_call_a_space_blocks")]
    #[test_case(Refusal::NotReadOnly { by: space() }, &[(READ_ONLY_COMMANDS, REFUSED_COMMAND)]; "a_command_that_does_more_than_read")]
    #[test_case(Refusal::OutsideProjects { by: space() }, &[(CHANGES_ONLY_IN_PROJECTS, REFUSED_CHANGE)]; "a_change_outside_its_projects")]
    #[test_case(blocked(LevelOwner::Task("scout".into())), &[]; "an_item_a_task_may_not_use")]
    #[test_case(blocked_push(LevelOwner::Agent("scout".into())), &[]; "a_call_an_agent_may_not_make")]
    #[test_case(Refusal::NotReadOnly { by: LevelOwner::Task("scout".into()) }, &[]; "a_command_a_task_may_not_run")]
    #[test_case(Refusal::OutsideProjects { by: LevelOwner::Agent("scout".into()) }, &[]; "a_change_an_agent_may_not_make")]
    #[test_case(Refusal::Paused { by: space() }, &[]; "a_paused_space")]
    fn a_refusal_is_filed_only_for_a_space(refusal: Refusal, items: &[(&str, &str)]) {
        let refused = || {
            let output = TextOutput::refused(refusal.to_string(), &refusal);
            done(
                SHELL_TOOL_NAME,
                ToolOutput::Plain(output),
                ToolOutcome::Denied,
            )
        };
        let nested = ran(CodeCall {
            status: CodeCallStatus::Refused,
            refusal: Some(Box::new(refusal.clone())),
            ..CodeCall::default()
        });
        let expected: Vec<_> = items
            .iter()
            .map(|(kind, item)| (*kind, *item, Some(GENERAL)))
            .collect();
        for done in [refused(), batched(refused()), nested] {
            let mut session = StoredSession::new(MODEL, CWD);
            file_uses(&mut session, &done);
            assert_eq!(filed(&session), expected);
        }
    }

    #[test_case(SERVING_PROVIDER, Some(ACCOUNT), Some("openai:work-api"); "a_provider")]
    #[test_case(SERVING_PROVIDER, None, None; "a_provider_without_accounts")]
    #[test_case("images:chatgpt", Some(ACCOUNT), None; "a_named_endpoint")]
    fn a_spend_files_the_account_a_limit_can_name(
        provider: &str,
        provider_account: Option<&str>,
        account: Option<&str>,
    ) {
        let mut session = StoredSession::new(MODEL, CWD);
        let spend = Spend {
            provider,
            provider_account,
            model: MODEL,
            purpose: LedgerPurpose::Chat,
            usage: SPENT,
            cost: Some(COST),
            billing: Billing::Api,
        };
        spend.file_in(&mut session);
        let used: Vec<_> = account
            .map(|account| (LimitPart::ProviderAccount.path(), account, None))
            .into_iter()
            .collect();
        assert_eq!(filed(&session), used);
    }
}
