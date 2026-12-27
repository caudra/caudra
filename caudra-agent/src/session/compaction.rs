//! Compacts a main conversation between runs, whichever front end runs it.

use caudra_providers::{AgentError, Billing, RequestOptions, TokenUsage};
use caudra_storage::usage_ledger::LedgerPurpose;

use super::turn::{TurnAssembler, TurnRoute};
use crate::agent::cache_warming::{CacheWarmer, WarmStop};
use crate::agent::{self, ActiveContext, CachePrefix, StandingState};
use crate::cancel::CancelToken;
use crate::embeddings::script::is_active_now;
use crate::hooks::handle::HookHandle;
use crate::mcp::code::catalog::Helpers;
use crate::nudge::Nudge;
use crate::permissions::PermissionManager;
use crate::tools::native::plan::PlanTarget;
use crate::tools::{TASK_TOOL_NAME, ToolFilter};
use crate::{AgentEvent, AgentMode, BackgroundReminderContext, EventSender, GoalHandle, History};

/// The selection the refreshed prefix describes once the summary replaced
/// the conversation.
pub struct Selection {
    /// The summary runs on the compaction model of `route.selected`; the
    /// refreshed prefix is built for `route.effective`.
    pub route: TurnRoute,
    pub mode: AgentMode,
    pub plan: Option<PlanTarget>,
    pub options: RequestOptions,
}

impl Selection {
    /// What the session's last turn or adoption left in force.
    pub fn settled(assembler: &TurnAssembler) -> Self {
        Self {
            route: TurnRoute {
                selected: assembler.model_slot().load_full(),
                effective: assembler.effective_model_slot().load_full(),
            },
            mode: AgentMode::clone(&assembler.mode()),
            plan: assembler.plan().cloned(),
            options: assembler.context_options().clone(),
        }
    }
}

/// What a compaction between runs reports to, charges, and leaves in force.
pub struct Compaction<'a> {
    pub event_tx: &'a EventSender,
    pub goal: &'a GoalHandle,
    /// Skips a provider retry's wait, as it does for a turn.
    pub retry_now: &'a Nudge,
    /// Stopped first: the prefix it keeps warm is about to change.
    pub cache_warmer: &'a CacheWarmer,
    pub selection: Selection,
}

/// Summarizes `history` in place, refreshing the session's standing context
/// for what follows. `cancel` drops the compaction with `history` as it was.
/// Returns what the summary cost; the caller saves the result and reports
/// `Done` once it did.
pub async fn compact_between_runs(
    assembler: &mut TurnAssembler,
    history: &mut History,
    compaction: Compaction<'_>,
    cancel: &CancelToken,
) -> Result<TokenUsage, AgentError> {
    cancel
        .race(Box::pin(compact(assembler, history, compaction, cancel)))
        .await
        .unwrap_or(Err(AgentError::Cancelled))
}

async fn compact(
    assembler: &mut TurnAssembler,
    history: &mut History,
    compaction: Compaction<'_>,
    cancel: &CancelToken,
) -> Result<TokenUsage, AgentError> {
    let Compaction {
        event_tx,
        goal,
        retry_now,
        cache_warmer,
        selection:
            Selection {
                route:
                    TurnRoute {
                        selected,
                        effective,
                    },
                mode,
                plan,
                options,
            },
    } = compaction;
    cache_warmer.stop(WarmStop::PrefixChanged);
    assembler.adopt_settings();
    let base = assembler.base();
    let (provider, model) = agent::resolve_compaction_model(
        &selected.provider,
        &selected.model,
        base.timeouts,
        &base.model_policy,
    )?;
    let extractor = agent::resolve_extractor(
        &base.config,
        &selected.provider,
        &selected.model,
        base.timeouts,
        &base.model_policy,
    )
    .await;
    let retention = agent::Retention::new(&base.permissions, goal, history);
    let last_request = assembler
        .last_request()
        .filter(|last| agent::reads_chat_cache(&model, &last.model));
    let projected = last_request.as_deref().map(|last| {
        agent::project_request(
            history.as_slice(),
            &last.tools,
            &last.model,
            last.provider.reasoning_transport(&last.model),
        )
    });
    let cache = last_request
        .as_deref()
        .zip(projected.as_deref())
        .map(|(last, messages)| CachePrefix {
            system: &last.system,
            tools: &last.tools,
            options: RequestOptions {
                purpose: Some(LedgerPurpose::Compaction.storage_name()),
                cross: None,
                space: Some(base.space.clone()),
                output: None,
                ..last.opts.clone()
            },
            cache_key: last.cache_key.as_ref(),
            messages,
        });
    event_tx.send(AgentEvent::Compacting)?;
    let mut prepared = agent::prepare_compaction(
        &*provider,
        &model,
        &effective.model,
        history,
        event_tx,
        &base.config,
        &base.space,
        extractor.as_ref(),
        retention,
        cache,
        cancel,
        retry_now,
    )
    .await?;
    drop(projected);
    for request in prepared.spend.requests() {
        record_spend(
            goal,
            &base.permissions,
            event_tx,
            request.usage,
            request.cost,
            request.billing,
        );
    }
    let usage = prepared.spend.summary_usage();
    prepared.validate()?;
    assembler.adopt_settings();
    let listed = if assembler.base().config.task_model_choice {
        agent::favorite_models(&assembler.base().model_policy).await
    } else {
        None
    };
    let tools = assembler.tools().clone();
    let tool_filter = assembler.effective_tool_filter();
    let refreshed = assembler
        .refresher(selected.model.clone())
        .refresh(
            &prepared.history,
            ActiveContext {
                provider: &effective.provider,
                model: &effective.model,
                tools: &tools,
                tool_filter: &tool_filter,
                mode: &mode,
                plan: plan.as_ref(),
                options: &options,
            },
        )
        .await?;
    let base = assembler.base();
    let mcp = assembler.mcp().cloned().map(|mcp| {
        if refreshed.tool_filter.is_read_only() {
            mcp.narrowed(&ToolFilter::ReadOnly(Box::new(ToolFilter::All)))
        } else {
            mcp
        }
    });
    let reminders = StandingState {
        environment: refreshed.environment.as_deref(),
        space: &base.space.shown(),
        instructions: refreshed.instructions.as_deref(),
        memory: refreshed.memory.as_deref(),
        configuration: refreshed.configuration.as_deref(),
        mode_notice: None,
        mode: &mode,
        autopilot: base
            .permissions
            .autopilot()
            .map(|autopilot| autopilot.is_engaged()),
        favorites: base.config.task_model_choice && refreshed.tool_filter.matches(TASK_TOOL_NAME),
        model_policy: &base.model_policy,
        mcp: mcp.as_ref(),
        helpers: Helpers {
            decisions: base.permissions.decisions().is_some(),
            embeddings: is_active_now().await,
        },
        tools: &refreshed.tool_filter,
    }
    .collect_with_favorites(prepared.history.as_slice(), listed);
    prepared.refresh_reminders(reminders);
    let hook = base
        .session_id
        .as_ref()
        .and_then(|session| HookHandle::lookup(session.id()));
    prepared.finish(
        history,
        event_tx,
        &base.config,
        BackgroundReminderContext {
            background: base.background.as_ref(),
            jobs: None,
            hook: hook.as_ref(),
        },
    )?;
    agent::append_post_compaction_instructions(history, event_tx, &base.config)?;
    Ok(usage)
}

/// Spend outside the agent's own turns, which the goal and an engaged
/// autopilot count as they count a turn's. A limit it reaches ends autopilot
/// as the agent's own spend would.
fn record_spend(
    goal: &GoalHandle,
    permissions: &PermissionManager,
    event_tx: &EventSender,
    usage: TokenUsage,
    cost: Option<f64>,
    billing: Billing,
) {
    goal.record_external_usage(usage, cost, billing);
    if let Some(ended) = permissions
        .autopilot()
        .and_then(|autopilot| autopilot.record_spend(cost, billing, &autopilot.limits()))
    {
        event_tx.try_send(ended);
    }
}
