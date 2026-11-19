use caudra_storage::agents::Resolution;
use caudra_storage::chains::{Chain, Charge, Spend, SpendReport, day_of};
use caudra_storage::id::AgentId;
use caudra_storage::mail::{
    AdmissionStatus, AgentPin, InboxCursor, InboxEntry, InboxKind, InboxPage, InboxQuery,
    MAX_DEAD_LETTERS, MAX_INBOX_PAGE, MAX_OUTCOME_RECORDS, MailOutcome, OUTCOME_RETENTION_MS,
    OutcomeKind,
};

use super::{HUB_STORE, MemoryMailStore};

impl MemoryMailStore {
    /// What the chains `token` starts may spend a day, as the token's owner set it.
    #[cfg(test)]
    pub(super) fn limit_token(&mut self, token: &str, micros: u64) {
        self.token_limits.insert(token.to_owned(), micros);
    }

    pub(super) fn open_chain(&mut self, chain_id: &str, root_ms: u64) -> &mut Chain {
        self.chains
            .entry(chain_id.to_owned())
            .or_insert_with(|| Chain {
                chain_id: chain_id.to_owned(),
                root_ms,
                spent_micros: 0,
                turns: 0,
                stopped: None,
                root_token: None,
            })
    }

    pub(super) fn charge(&mut self, report: &SpendReport, now_ms: u64) -> Charge {
        if !self.reports.insert(report.turn_key.clone()) {
            return Charge::Duplicate;
        }
        let day = day_of(now_ms);
        let add = |spend: &mut Spend| {
            spend.micros += report.spend.micros;
            spend.turns += report.spend.turns;
        };
        if let Some(agent) = report.agent {
            add(self.agent_spend.entry((agent, day)).or_default());
        }
        if let Some(chain_id) = &report.chain_id {
            let chain = self.open_chain(chain_id, now_ms);
            chain.spent_micros += report.spend.micros;
            chain.turns += report.spend.turns;
            if let Some(token) = chain.root_token.clone() {
                add(self.token_spend.entry((token, day)).or_default());
            }
        }
        Charge::Charged
    }

    pub(super) fn waiting_pins(&self) -> Vec<AgentPin> {
        self.aliases
            .values()
            .flatten()
            .filter(|binding| {
                binding.retired_ms.is_none()
                    && self
                        .queue
                        .values()
                        .any(|row| row.mail.agent == binding.agent && row.admission.is_none())
            })
            .filter_map(|binding| {
                let agent = self.agents.get(&binding.agent)?;
                Some(AgentPin {
                    agent: agent.id,
                    alias: binding.alias.clone(),
                    node: agent.node.clone(),
                    origin_hub: agent.origin_hub.clone(),
                    generated: agent.generated,
                    created_ms: agent.created_ms,
                    seen_ms: agent.seen_ms,
                })
            })
            .collect()
    }

    pub(super) fn resolve_alias(
        &self,
        alias: &str,
        agent: Option<&AgentId>,
    ) -> Result<Resolution, String> {
        let binding = self.aliases.get(alias).and_then(|bindings| {
            bindings
                .iter()
                .rev()
                .find(|binding| agent.is_none_or(|agent| binding.agent == *agent))
        });
        let Some(binding) = binding else {
            return Ok(Resolution::Unknown);
        };
        if binding.retired_ms.is_some() {
            return Ok(Resolution::Retired {
                agent: binding.agent,
            });
        }
        if binding.requires_agent_id && agent.is_none() {
            return Ok(Resolution::RequiresAgentId);
        }
        let agent = self.agents.get(&binding.agent).ok_or(HUB_STORE)?.clone();
        Ok(Resolution::Agent {
            agent,
            binding: binding.clone(),
        })
    }

    pub(super) fn finish(
        &mut self,
        id: i64,
        kind: OutcomeKind,
        reason: Option<&str>,
        now_ms: u64,
    ) -> bool {
        let Some(row) = self.queue.remove(&id) else {
            return false;
        };
        self.outcomes.insert(
            id,
            MailOutcome {
                id,
                agent: row.mail.agent,
                sender_route: row.mail.sender_route,
                message_id: row.mail.message_id,
                kind,
                reason: reason.map(str::to_owned),
                delivery: matches!(kind, OutcomeKind::Expired | OutcomeKind::DeadLettered)
                    .then_some(row.mail.delivery),
                created_ms: row.mail.created_ms,
                finished_ms: now_ms,
                attempts: row.attempts,
                chain: row.mail.chain,
            },
        );
        self.trim(kind);
        true
    }

    fn trim(&mut self, kind: OutcomeKind) {
        let limit = if matches!(kind, OutcomeKind::Expired | OutcomeKind::DeadLettered) {
            MAX_DEAD_LETTERS
        } else {
            MAX_OUTCOME_RECORDS
        };
        let excess: Vec<_> = self
            .outcomes
            .iter()
            .rev()
            .filter(|(_, outcome)| outcome.kind == kind)
            .skip(limit)
            .map(|(&id, _)| id)
            .collect();
        for id in excess {
            self.outcomes.remove(&id);
        }
    }

    pub(super) fn expire_rows(&mut self, now_ms: u64) -> usize {
        let expired: Vec<_> = self
            .queue
            .values()
            .filter(|row| row.mail.expires_ms <= now_ms)
            .map(|row| (row.id, row.problem.clone()))
            .collect();
        for (id, reason) in &expired {
            self.finish(*id, OutcomeKind::Expired, reason.as_deref(), now_ms);
        }
        self.outcomes
            .retain(|_, outcome| outcome.finished_ms > now_ms.saturating_sub(OUTCOME_RETENTION_MS));
        expired.len()
    }

    pub(super) fn inbox_page(&self, query: &InboxQuery) -> InboxPage {
        let queued = self.queue.values().filter_map(|row| {
            let kind = match &row.admission {
                Some(admission) if admission.status == AdmissionStatus::Held => InboxKind::Held,
                None if row.problem.is_some() => InboxKind::QueueProblem,
                _ => return None,
            };
            Some(InboxEntry {
                id: row.id,
                kind,
                agent: row.mail.agent,
                sender_route: row.mail.sender_route.clone(),
                message_id: row.mail.message_id.clone(),
                delivery: row.mail.delivery.clone(),
                created_ms: row.mail.created_ms,
                expires_ms: Some(row.mail.expires_ms),
                finished_ms: None,
                attempts: row.attempts,
                reason: row.problem.clone(),
            })
        });
        let outcomes = self.outcomes.values().filter_map(|row| {
            let kind = match row.kind {
                OutcomeKind::Expired => InboxKind::Expired,
                OutcomeKind::DeadLettered => InboxKind::DeadLettered,
                _ => return None,
            };
            Some(InboxEntry {
                id: row.id,
                kind,
                agent: row.agent,
                sender_route: row.sender_route.clone(),
                message_id: row.message_id.clone(),
                delivery: row.delivery.clone()?,
                created_ms: row.created_ms,
                expires_ms: None,
                finished_ms: Some(row.finished_ms),
                attempts: row.attempts,
                reason: row.reason.clone(),
            })
        });
        let mut entries: Vec<_> = queued
            .chain(outcomes)
            .filter(|entry| {
                (query.kinds.is_empty() || query.kinds.contains(&entry.kind))
                    && query.agent.is_none_or(|agent| agent == entry.agent)
                    && query.before.is_none_or(|before| entry.id < before.0)
            })
            .collect();
        entries.sort_unstable_by_key(|entry| -entry.id);
        let limit = query.limit.clamp(1, MAX_INBOX_PAGE);
        let next = (entries.len() > limit).then(|| InboxCursor(entries[limit - 1].id));
        entries.truncate(limit);
        InboxPage { entries, next }
    }
}
