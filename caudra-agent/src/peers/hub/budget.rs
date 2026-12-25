//! The hub's budgets: what an agent may spend a day, what one chain of
//! agent turns may cost, what the chains an ingress token starts may spend,
//! and how often an agent wakes. Mail also waits while the space an agent
//! belongs to is held. [`Budgets`] is the [`WakeAdmission`] a hub installs,
//! asked before a send, a wake, and a drain to a live holder.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::Duration;

use caudra_config::spaces::{SpaceContext, SpaceView};
use caudra_providers::Model;
use caudra_providers::spending::held_back;
use caudra_storage::StateDir;
use caudra_storage::agents::{AgentBudget, AgentDefinition, WakeLimits};
use caudra_storage::chains::{
    Chain, MICROS_PER_USD, Spend, SpendReport, TURN_KEY_NODE_SEPARATOR, day_of,
};
use caudra_storage::id::AgentId;
use caudra_storage::spaces::ItemKind;

use super::wake::{AdmissionRefusal, AdmissionRequest, Stage, WakeAdmission};
use super::{CHAIN_STOPPED, MailStore, RouterState, SPENT_ELSEWHERE, lock};
use crate::peers::mail::{CHARGE_UNRECORDED, TurnSpend};

pub const DAILY_SPENT: &str = "The agent spent its daily budget; mail waits until the next UTC day";
pub const CHAIN_SPENT: &str = "This chain of agent turns spent the recipient's chain budget";
pub const CHAIN_TURNS_SPENT: &str =
    "This chain of agent turns took as many turns as the recipient's chain budget allows";
pub const TOKEN_SPENT: &str = "The ingress token that started this chain spent its daily budget; mail waits until the next UTC day";
pub const WAKES_PER_HOUR: &str = "The agent woke as often this hour as its wake limit allows";
pub const WAKES_CONCURRENT: &str = "The agent runs as many wakes at once as its wake limit allows";
const HOUR: Duration = Duration::from_secs(60 * 60);

/// A store failure, which the node answers by reporting the spend again.
fn unrecorded(error: String) -> String {
    tracing::warn!(%error, "the hub could not record a spend report");
    CHARGE_UNRECORDED.into()
}

/// Agent wake limits and spend budgets, read from the hub's store, and the
/// spaces the agents belong to.
#[cfg_attr(test, derive(Default))]
pub struct Budgets {
    /// Where the spaces are stored, `None` for agents that belong to none.
    spaces: Option<StateDir>,
    wakes: Mutex<HashMap<AgentId, WakeLog>>,
}

#[derive(Default)]
struct WakeLog {
    started_ms: VecDeque<u64>,
    running: u32,
}

impl WakeAdmission for Budgets {
    fn admit(
        &self,
        store: &mut dyn MailStore,
        request: &AdmissionRequest<'_>,
    ) -> Result<(), AdmissionRefusal> {
        let day = day_of(request.now_ms);
        let chain = match request.chain {
            Some(chain_id) => store.chain(chain_id).map_err(AdmissionRefusal::Store)?,
            None => None,
        };
        if let Some(chain) = &chain {
            if chain.stopped.is_some() {
                return Err(AdmissionRefusal::Limit(CHAIN_STOPPED.into()));
            }
            check_chain_token(store, chain, day)?;
        }
        let Some(recipient) = request.recipient else {
            return Ok(());
        };
        let Some(definition) = definition(store, recipient)? else {
            return Ok(());
        };
        if let Some(budget) = &definition.budget {
            check_chain(budget, chain.as_ref())?;
            if request.stage != Stage::Send {
                check_daily(store, recipient, budget, day)?;
            }
        }
        if request.stage == Stage::Wake {
            self.start_wake(recipient, definition.wake, request.now_ms)?;
        }
        Ok(())
    }

    /// Refuses while the space of `agent` is paused, or has spent the budget
    /// that pays for its model.
    fn check_home(
        &self,
        store: &mut dyn MailStore,
        agent: &AgentId,
    ) -> Result<(), AdmissionRefusal> {
        let Some(state) = &self.spaces else {
            return Ok(());
        };
        let Some(definition) = definition(store, agent)? else {
            return Ok(());
        };
        let home = SpaceContext::enter_home(state, ItemKind::Agent, &agent.to_string())
            .map_err(|error| AdmissionRefusal::Store(error.to_string()))?;
        let view = home.held();
        let held = view.check_running().err().or_else(|| {
            let model = budgeted_model(&view, definition.model.as_deref())?;
            held_back(&home, &model)
        });
        match held {
            Some(refusal) => Err(AdmissionRefusal::Limit(refusal.to_string())),
            None => Ok(()),
        }
    }

    fn finished(&self, agent: &AgentId, put_off: bool) {
        if let Some(log) = lock(&self.wakes).get_mut(agent) {
            log.running = log.running.saturating_sub(1);
            if put_off {
                log.started_ms.pop_back();
            }
        }
    }
}

impl<S: MailStore> RouterState<S> {
    /// Charges `spend`, reported by `endpoint`, once per turn key of its
    /// machine. Only an agent pinned to that machine is charged.
    pub(super) fn charge(
        &mut self,
        endpoint: u64,
        spend: TurnSpend,
        now_ms: u64,
    ) -> Result<(), String> {
        let node = &self.endpoints[&endpoint].node.id;
        if let Some(agent) = &spend.agent
            && self
                .store
                .agent(agent)
                .map_err(unrecorded)?
                .is_none_or(|agent| agent.node != *node)
        {
            return Err(SPENT_ELSEWHERE.into());
        }
        let report = SpendReport {
            turn_key: format!("{node}{TURN_KEY_NODE_SEPARATOR}{}", spend.turn_key),
            agent: spend.agent,
            chain_id: spend.chain,
            spend: Spend {
                micros: spend.micros,
                turns: spend.turns,
            },
        };
        self.store.report(&report, now_ms).map_err(unrecorded)?;
        if let Some(chain) = &report.chain_id
            && let Err(AdmissionRefusal::ChainSpent(reason)) =
                self.admission(Stage::Send, report.agent.as_ref(), Some(chain), now_ms)
        {
            self.exhaust_chain(chain, &reason, now_ms);
        }
        Ok(())
    }
}

impl Budgets {
    /// The budgets of a hub whose agents belong to the spaces in `state`.
    /// The hub keeps a [`SpaceContext`] of them, so that no check has to open
    /// them again.
    pub fn new(state: StateDir) -> Self {
        Self {
            spaces: Some(state),
            wakes: Mutex::default(),
        }
    }

    /// Counts a wake of `agent` unless its limits are reached.
    fn start_wake(
        &self,
        agent: &AgentId,
        limits: WakeLimits,
        now_ms: u64,
    ) -> Result<(), AdmissionRefusal> {
        let mut wakes = lock(&self.wakes);
        let window = now_ms.saturating_sub(HOUR.as_millis() as u64);
        wakes.retain(|_, log| {
            while log
                .started_ms
                .front()
                .is_some_and(|&started| started <= window)
            {
                log.started_ms.pop_front();
            }
            log.running > 0 || !log.started_ms.is_empty()
        });
        let log = wakes.entry(*agent).or_default();
        if log.started_ms.len() >= limits.per_hour.get() as usize {
            return Err(AdmissionRefusal::Limit(WAKES_PER_HOUR.into()));
        }
        if log.running >= limits.max_concurrent.get() {
            return Err(AdmissionRefusal::Limit(WAKES_CONCURRENT.into()));
        }
        log.started_ms.push_back(now_ms);
        log.running += 1;
        Ok(())
    }
}

/// The `model` of an agent of `home` when a budget there may have to pay for
/// it. Most spaces have none, and looking up a model reads the config.
fn budgeted_model(home: &SpaceView, model: Option<&str>) -> Option<Model> {
    home.limits().budgets().next()?;
    Model::from_spec(model?).ok()
}

/// A persistent agent's definition; `None` for any other recipient.
fn definition(
    store: &mut dyn MailStore,
    agent: &AgentId,
) -> Result<Option<AgentDefinition>, AdmissionRefusal> {
    if !store
        .agent(agent)
        .map_err(AdmissionRefusal::Store)?
        .is_some_and(|agent| agent.persistent)
    {
        return Ok(None);
    }
    Ok(store
        .revision(agent)
        .map_err(AdmissionRefusal::Store)?
        .map(|revision| revision.definition))
}

fn check_chain_token(
    store: &mut dyn MailStore,
    chain: &Chain,
    day: u64,
) -> Result<(), AdmissionRefusal> {
    let Some(token) = &chain.root_token else {
        return Ok(());
    };
    let Some(limit) = store.token_limit(token).map_err(AdmissionRefusal::Store)? else {
        return Ok(());
    };
    let spent = store
        .token_spend(token, day)
        .map_err(AdmissionRefusal::Store)?;
    if spent.micros >= limit {
        return Err(AdmissionRefusal::Limit(TOKEN_SPENT.into()));
    }
    Ok(())
}

fn check_chain(budget: &AgentBudget, chain: Option<&Chain>) -> Result<(), AdmissionRefusal> {
    let Some(chain) = chain else {
        return Ok(());
    };
    if budget
        .chain_usd
        .is_some_and(|usd| chain.spent_micros >= usd_micros(usd))
    {
        return Err(AdmissionRefusal::ChainSpent(CHAIN_SPENT.into()));
    }
    if budget
        .chain_turns
        .is_some_and(|turns| chain.turns >= u64::from(turns))
    {
        return Err(AdmissionRefusal::ChainSpent(CHAIN_TURNS_SPENT.into()));
    }
    Ok(())
}

fn check_daily(
    store: &mut dyn MailStore,
    agent: &AgentId,
    budget: &AgentBudget,
    day: u64,
) -> Result<(), AdmissionRefusal> {
    let Some(usd) = budget.daily_usd else {
        return Ok(());
    };
    let spent = store
        .agent_spend(agent, day)
        .map_err(AdmissionRefusal::Store)?;
    if spent.micros >= usd_micros(usd) {
        return Err(AdmissionRefusal::Limit(DAILY_SPENT.into()));
    }
    Ok(())
}

/// `usd` in micro-USD, rounded up so a budget never admits past itself.
pub fn usd_micros(usd: f64) -> u64 {
    (usd * MICROS_PER_USD).ceil() as u64
}

#[cfg(test)]
mod tests {
    use caudra_storage::spaces::GENERAL;
    use tempfile::tempdir;

    use super::{SpaceContext, StateDir, budgeted_model};
    use crate::hold::tests::spend_dollars;

    const MODEL: &str = "anthropic/claude-opus-4-8";

    #[test]
    fn a_model_is_looked_up_only_where_a_budget_may_have_to_pay_for_it() {
        let directory = tempdir().unwrap();
        let state = StateDir::from_path(directory.path().to_owned());
        let looked_up = || {
            let home = SpaceContext::enter(&state, None, GENERAL).unwrap().held();
            budgeted_model(&home, Some(MODEL)).is_some()
        };

        assert!(!looked_up());
        spend_dollars(&state, GENERAL);
        assert!(looked_up());
    }
}
