use std::sync::Arc;

use super::mail::SettlementToken;
use caudra_storage::agents::{
    Agent, AgentError, AgentRegistry, ConversationBinding, Resolution, Revision,
};
use caudra_storage::chains::{Chain, Chains, Charge, LinkRecipient, MailLink, Spend, SpendReport};
use caudra_storage::id::{MailTokenId, SessionId};
use caudra_storage::mail::{Admission, InboxPage, InboxQuery, MailOutcome, Settlement};
use caudra_storage::mail_ingress::IngressTokens;
use caudra_storage::spaces::Spaces;
use caudra_storage::{StateDir, id::AgentId, mail};

use super::hub::{AgentPin, MailCounts, MailStore, NewMail, QueuedMail, Subscriber};

/// Called after a write that may change what the inbox lists.
pub type InboxChanged = Arc<dyn Fn() + Send + Sync>;

pub struct SqliteMailStore {
    queue: mail::MailQueue,
    agents: AgentRegistry,
    chains: Chains,
    tokens: IngressTokens,
    changed: Option<InboxChanged>,
}

impl SqliteMailStore {
    pub fn open(state: &StateDir) -> Result<Self, String> {
        Ok(Self {
            queue: mail::MailQueue::open(state).map_err(|error| error.to_string())?,
            agents: AgentRegistry::open(state).map_err(|error| error.to_string())?,
            chains: Chains::open(state).map_err(|error| error.to_string())?,
            tokens: IngressTokens::open(state).map_err(|error| error.to_string())?,
            changed: None,
        })
    }

    /// Tells `changed` of every write that may change the inbox.
    pub fn telling(self, changed: InboxChanged) -> Self {
        Self {
            changed: Some(changed),
            ..self
        }
    }

    fn tell(&self) {
        if let Some(changed) = &self.changed {
            changed();
        }
    }

    fn told<T, E: ToString>(&self, written: Result<T, E>) -> Result<T, String> {
        let written = written.map_err(|error| error.to_string())?;
        self.tell();
        Ok(written)
    }
}

impl MailStore for SqliteMailStore {
    fn spaces(&self) -> Option<Spaces<'_>> {
        Some(self.agents.spaces())
    }
    fn inbox_changed(&self) {
        self.tell();
    }

    fn resolve(&mut self, alias: &str, agent: Option<&AgentId>) -> Result<Resolution, String> {
        self.agents
            .resolve(alias, agent)
            .map_err(|error| error.to_string())
    }
    fn agent(&mut self, agent: &AgentId) -> Result<Option<Agent>, String> {
        self.agents.agent(agent).map_err(|error| error.to_string())
    }
    fn alias(&mut self, agent: &AgentId) -> Result<Option<String>, String> {
        self.agents
            .alias_of(agent)
            .map(|binding| binding.map(|binding| binding.alias))
            .map_err(|error| error.to_string())
    }
    fn conversation(&mut self, agent: &AgentId) -> Result<Option<ConversationBinding>, String> {
        self.agents
            .conversation(agent)
            .map_err(|error| error.to_string())
    }
    fn revision(&mut self, agent: &AgentId) -> Result<Option<Revision>, String> {
        self.agents
            .current(agent)
            .map_err(|error| error.to_string())
    }
    fn mark_admitted(&mut self, id: i64, admission: &Admission) -> Result<bool, String> {
        self.told(self.queue.mark_admitted(id, admission))
    }
    fn settle(&mut self, token: &SettlementToken, now_ms: u64) -> Result<Settlement, String> {
        let settled = self
            .queue
            .settle(token.row, &token.agent, &token.nonce, now_ms);
        self.told(settled)
    }
    fn reject(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String> {
        let rejected = self.queue.reject(id, reason, now_ms);
        self.told(rejected)
    }
    fn dead_letter(&mut self, id: i64, reason: &str, now_ms: u64) -> Result<bool, String> {
        let dead = self.queue.dead_letter(id, reason, now_ms);
        self.told(dead)
    }
    fn note_problem(&mut self, id: i64, reason: &str) -> Result<bool, String> {
        let news = self
            .queue
            .note_problem(id, reason)
            .map_err(|error| error.to_string())?;
        if news {
            self.tell();
        }
        Ok(news)
    }
    fn outcome(&mut self, id: i64) -> Result<Option<MailOutcome>, String> {
        self.queue.outcome(id).map_err(|error| error.to_string())
    }
    fn inbox(&mut self, query: &InboxQuery) -> Result<InboxPage, String> {
        self.queue.inbox(query).map_err(|error| error.to_string())
    }
    fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String> {
        self.queue.pin(alias).map_err(|error| error.to_string())
    }

    fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String> {
        self.queue
            .insert_pin(pin)
            .map_err(|error| error.to_string())
    }

    fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String> {
        self.queue
            .touch(agent, seen_ms)
            .map_err(|error| error.to_string())
    }

    fn holder(&mut self, agent: &AgentId) -> Result<Option<SessionId>, String> {
        self.queue.holder(agent).map_err(|error| error.to_string())
    }

    fn hold(&mut self, agent: &AgentId, session: SessionId) -> Result<(), String> {
        self.queue
            .hold(agent, session)
            .map_err(|error| error.to_string())
    }

    fn held_by(&mut self, session: SessionId) -> Result<Vec<AgentPin>, String> {
        self.queue
            .held_by(session)
            .map_err(|error| error.to_string())
    }

    fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String> {
        self.queue
            .prune(seen_before_ms)
            .map_err(|error| error.to_string())
    }

    fn queued_id(
        &mut self,
        agent: &AgentId,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<i64>, String> {
        self.queue
            .queued_id(agent, sender_route, message_id)
            .map_err(|error| error.to_string())
    }

    fn enqueue(&mut self, mail: &NewMail) -> Result<i64, String> {
        let enqueued = self.queue.enqueue(mail);
        self.told(enqueued)
    }

    fn replace(&mut self, id: i64, message_id: &str, delivery: &str) -> Result<bool, String> {
        let replaced = self.queue.replace(id, message_id, delivery);
        self.told(replaced)
    }

    fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String> {
        self.queue.queued(agent).map_err(|error| error.to_string())
    }

    fn queued_row(&mut self, id: i64) -> Result<Option<QueuedMail>, String> {
        self.queue.queued_row(id).map_err(|error| error.to_string())
    }

    fn attempted(&mut self, id: i64) -> Result<(), String> {
        self.queue.attempted(id).map_err(|error| error.to_string())
    }

    fn unattempted(&mut self, id: i64) -> Result<(), String> {
        (self.queue.unattempted(id)).map_err(|error| error.to_string())
    }

    #[cfg(debug_assertions)]
    fn delete(&mut self, id: i64) -> Result<(), String> {
        self.told(self.queue.delete(id))
    }

    fn expire(&mut self, now_ms: u64) -> Result<usize, String> {
        let expired = self
            .queue
            .expire(now_ms)
            .map_err(|error| error.to_string())?;
        if expired > 0 {
            self.tell();
        }
        Ok(expired)
    }

    fn prune_chains(&mut self, now_ms: u64) -> Result<(), String> {
        self.chains.prune(now_ms).map_err(|error| error.to_string())
    }

    fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String> {
        self.queue.counts(agent).map_err(|error| error.to_string())
    }

    fn link(&mut self, link: &MailLink) -> Result<(), String> {
        self.chains
            .link(link)
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn linked(
        &mut self,
        recipient: &LinkRecipient,
        sender_route: &str,
        message_id: &str,
    ) -> Result<Option<MailLink>, String> {
        self.chains
            .linked(recipient, sender_route, message_id)
            .map_err(|error| error.to_string())
    }

    fn delivered(&mut self, sender_route: &str, message_id: &str) -> Result<bool, String> {
        self.chains
            .delivered(sender_route, message_id)
            .map_err(|error| error.to_string())
    }

    fn chain(&mut self, chain_id: &str) -> Result<Option<Chain>, String> {
        self.chains
            .chain(chain_id)
            .map_err(|error| error.to_string())
    }

    fn stop_chain(&mut self, chain_id: &str, reason: &str) -> Result<bool, String> {
        self.chains
            .stop(chain_id, reason)
            .map_err(|error| error.to_string())
    }

    fn root_token(&mut self, chain_id: &str, token: &str, now_ms: u64) -> Result<(), String> {
        self.chains
            .root_token(chain_id, token, now_ms)
            .map_err(|error| error.to_string())
    }

    fn report(&mut self, report: &SpendReport, now_ms: u64) -> Result<Charge, String> {
        self.chains
            .report(report, now_ms)
            .map_err(|error| error.to_string())
    }

    fn agent_spend(&mut self, agent: &AgentId, day: u64) -> Result<Spend, String> {
        self.chains
            .agent_spend(agent, day)
            .map_err(|error| error.to_string())
    }

    fn token_spend(&mut self, token: &str, day: u64) -> Result<Spend, String> {
        self.chains
            .token_spend(token, day)
            .map_err(|error| error.to_string())
    }

    fn token_limit(&mut self, token: &str) -> Result<Option<u64>, String> {
        let Ok(token) = token.parse::<MailTokenId>() else {
            return Ok(None);
        };
        self.tokens
            .daily_micros(&token)
            .map_err(|error| error.to_string())
    }

    fn dead_letter_chain(
        &mut self,
        chain_id: &str,
        reason: &str,
        now_ms: u64,
    ) -> Result<Vec<i64>, String> {
        let dead = self.queue.dead_letter_chain(chain_id, reason, now_ms);
        self.told(dead)
    }

    fn waiting(&mut self) -> Result<Vec<AgentPin>, String> {
        self.queue.waiting().map_err(|error| error.to_string())
    }

    fn paused(&mut self) -> Result<bool, String> {
        self.chains.paused().map_err(|error| error.to_string())
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), String> {
        let set = self.chains.set_paused(paused);
        self.told(set)
    }

    fn subscribers(&mut self) -> Result<Vec<Subscriber>, String> {
        let unreadable = |error: AgentError| error.to_string();
        let mut subscribers = Vec::new();
        for agent in self.agents.persistent_agents().map_err(unreadable)? {
            let alias = self.agents.alias_of(&agent.id).map_err(unreadable)?;
            let revision = self.agents.current(&agent.id).map_err(unreadable)?;
            if let (Some(alias), Some(revision)) = (alias, revision) {
                subscribers.push(Subscriber {
                    agent: agent.id,
                    alias: alias.alias,
                    subscriptions: revision.definition.subscriptions,
                });
            }
        }
        Ok(subscribers)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::peers::mail::SettlementToken;
    use caudra_storage::StateDir;
    use caudra_storage::id::{AgentId, SessionId};
    use caudra_storage::mail::{
        Admission, AdmissionStatus, InboxKind, InboxQuery, OutcomeKind, Settlement,
    };
    use tempfile::{TempDir, tempdir};
    use test_case::test_case;

    use super::SqliteMailStore;
    use crate::peers::hub::{
        AgentPin, MailCounts, MailStore, MemoryMailStore, NewMail, QueuedMail,
    };

    const ALIAS: &str = "ci-watcher";
    const OTHER_ALIAS: &str = "release-watcher";
    const NODE: &str = "laptop";
    const OTHER_NODE: &str = "desktop";
    const HUB: &str = "hub";
    const ROUTE: &str = "sender-route";
    const OTHER_ROUTE: &str = "other-sender-route";
    const MESSAGE: &str = "first-message";
    const OTHER_MESSAGE: &str = "second-message";
    const DELIVERY: &str = r#"{"text":"The build failed"}"#;
    const OTHER_DELIVERY: &str = r#"{"text":"The build passed"}"#;
    const NOW: u64 = 100;
    const EXPIRES: u64 = 200;
    const MISSING_ROW: i64 = -1;
    const SETTLEMENT_TOKEN: &str = "settlement-token";
    const WRONG_TOKEN: &str = "wrong-token";
    const PROBLEM: &str = "Recipient offline";
    const OTHER_PROBLEM: &str = "Recipient paused";

    fn store(sqlite: bool) -> (TempDir, Box<dyn MailStore>) {
        let temp = tempdir().unwrap();
        let store: Box<dyn MailStore> = if sqlite {
            Box::new(SqliteMailStore::open(&StateDir::from_path(temp.path().to_owned())).unwrap())
        } else {
            Box::new(MemoryMailStore::default())
        };
        (temp, store)
    }

    fn pin(alias: &str) -> AgentPin {
        AgentPin {
            agent: AgentId::generate(),
            alias: alias.into(),
            node: NODE.into(),
            origin_hub: HUB.into(),
            generated: true,
            created_ms: NOW,
            seen_ms: NOW,
        }
    }

    fn mail(pin: &AgentPin) -> NewMail {
        NewMail {
            agent: pin.agent,
            sender_route: ROUTE.into(),
            message_id: MESSAGE.into(),
            delivery: DELIVERY.into(),
            created_ms: NOW,
            expires_ms: EXPIRES,
            chain: None,
        }
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn phase3_store_admission_settlement_and_inbox_parity(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let pin = pin(ALIAS);
        store.insert_pin(&pin).unwrap();
        let id = store.enqueue(&mail(&pin)).unwrap();
        let mut token = SettlementToken {
            row: id,
            agent: pin.agent,
            nonce: SETTLEMENT_TOKEN.into(),
        };
        assert_eq!(store.settle(&token, NOW).unwrap(), Settlement::NotAdmitted);
        store
            .mark_admitted(
                id,
                &Admission {
                    status: AdmissionStatus::Held,
                    token: SETTLEMENT_TOKEN.into(),
                    admitted_ms: NOW,
                },
            )
            .unwrap();
        assert_eq!(store.counts(&pin.agent).unwrap().agent, 1);
        let query = InboxQuery {
            agent: Some(pin.agent),
            kinds: vec![],
            before: None,
            limit: 1,
        };
        let held = store.inbox(&query).unwrap();
        assert_eq!(held.entries.len(), 1);
        assert_eq!(held.entries[0].kind, InboxKind::Held);
        token.nonce = WRONG_TOKEN.into();
        assert_eq!(store.settle(&token, NOW).unwrap(), Settlement::Mismatch);
        token.nonce = SETTLEMENT_TOKEN.into();
        assert_eq!(store.settle(&token, NOW).unwrap(), Settlement::Settled);
        assert_eq!(
            store.settle(&token, NOW).unwrap(),
            Settlement::AlreadySettled
        );
        assert_eq!(
            store.outcome(id).unwrap().unwrap().kind,
            OutcomeKind::Settled
        );
        assert!(store.inbox(&query).unwrap().entries.is_empty());
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn phase3_store_terminal_outcomes_and_pagination(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let pin = pin(ALIAS);
        store.insert_pin(&pin).unwrap();
        let first = store.enqueue(&mail(&pin)).unwrap();
        store.note_problem(first, PROBLEM).unwrap();
        let mut second = mail(&pin);
        second.message_id = OTHER_MESSAGE.into();
        let last = store.enqueue(&second).unwrap();
        store.dead_letter(last, PROBLEM, NOW).unwrap();
        store.expire(EXPIRES).unwrap();
        let mut query = InboxQuery {
            agent: None,
            kinds: vec![],
            before: None,
            limit: 1,
        };
        let page = store.inbox(&query).unwrap();
        assert_eq!(page.entries[0].id, last);
        assert_eq!(page.entries[0].kind, InboxKind::DeadLettered);
        query.before = page.next;
        let page = store.inbox(&query).unwrap();
        assert_eq!(page.entries[0].id, first);
        assert_eq!(page.entries[0].kind, InboxKind::Expired);
        assert_eq!(page.entries[0].reason.as_deref(), Some(PROBLEM));
        assert_eq!(page.next, None);
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn first_pin_wins_and_touch_preserves_identity(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let mut first = pin(ALIAS);
        assert_eq!(store.pin(ALIAS).unwrap(), None);
        store.insert_pin(&first).unwrap();
        let mut second = pin(ALIAS);
        second.node = OTHER_NODE.into();
        store.insert_pin(&second).unwrap();
        assert_eq!(store.pin(ALIAS).unwrap(), Some(first.clone()));
        store.touch(&first.agent, EXPIRES).unwrap();
        first.seen_ms = EXPIRES;
        assert_eq!(store.pin(ALIAS).unwrap(), Some(first));
        store.touch(&second.agent, EXPIRES).unwrap();
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn an_attempt_can_be_taken_back(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let pin = pin(ALIAS);
        store.insert_pin(&pin).unwrap();
        let id = store.enqueue(&mail(&pin)).unwrap();
        store.attempted(id).unwrap();

        for _ in 0..2 {
            store.unattempted(id).unwrap();
            assert_eq!(store.queued_row(id).unwrap().unwrap().attempts, 0);
        }
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn dedup_keeps_original_mail_and_attempts_in_id_order(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let first = pin(ALIAS);
        let second = pin(OTHER_ALIAS);
        store.insert_pin(&first).unwrap();
        store.insert_pin(&second).unwrap();
        let first_mail = mail(&first);
        let first_id = store.enqueue(&first_mail).unwrap();
        store.attempted(first_id).unwrap();
        let mut duplicate = first_mail.clone();
        duplicate.delivery = OTHER_DELIVERY.into();
        duplicate.expires_ms += 1;
        assert_eq!(store.enqueue(&duplicate).unwrap(), first_id);
        assert_eq!(
            store.queued_id(&first.agent, ROUTE, MESSAGE).unwrap(),
            Some(first_id)
        );
        assert_eq!(
            store.queued_id(&second.agent, ROUTE, MESSAGE).unwrap(),
            None
        );

        let mut other_message = first_mail.clone();
        other_message.message_id = OTHER_MESSAGE.into();
        other_message.created_ms -= 1;
        let second_id = store.enqueue(&other_message).unwrap();
        let mut other_sender = first_mail.clone();
        other_sender.sender_route = OTHER_ROUTE.into();
        let third_id = store.enqueue(&other_sender).unwrap();
        assert!(first_id < second_id && second_id < third_id);
        assert_eq!(
            store.queued(&first.agent).unwrap(),
            vec![
                QueuedMail {
                    id: first_id,
                    mail: first_mail,
                    attempts: 1,
                    admission: None,
                    problem: None,
                },
                QueuedMail {
                    id: second_id,
                    mail: other_message,
                    attempts: 0,
                    admission: None,
                    problem: None,
                },
                QueuedMail {
                    id: third_id,
                    mail: other_sender,
                    attempts: 0,
                    admission: None,
                    problem: None,
                },
            ]
        );
        assert!(store.queued(&second.agent).unwrap().is_empty());
        assert_eq!(
            store.counts(&first.agent).unwrap(),
            MailCounts { agent: 3, total: 3 }
        );
        assert_eq!(
            store.counts(&second.agent).unwrap(),
            MailCounts { agent: 0, total: 3 }
        );
        store.delete(second_id).unwrap();
        store.delete(second_id).unwrap();
        store.attempted(MISSING_ROW).unwrap();
        assert_eq!(
            store.queued_id(&first.agent, ROUTE, OTHER_MESSAGE).unwrap(),
            None
        );
        assert_eq!(
            store.counts(&first.agent).unwrap(),
            MailCounts { agent: 2, total: 2 }
        );
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn expiry_is_inclusive_and_counts_each_agent(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let first = pin(ALIAS);
        let second = pin(OTHER_ALIAS);
        store.insert_pin(&first).unwrap();
        store.insert_pin(&second).unwrap();
        store.enqueue(&mail(&first)).unwrap();
        let mut later = mail(&second);
        later.message_id = OTHER_MESSAGE.into();
        later.expires_ms += 1;
        store.enqueue(&later).unwrap();
        assert_eq!(
            store.counts(&first.agent).unwrap(),
            MailCounts { agent: 1, total: 2 }
        );
        assert_eq!(store.expire(EXPIRES - 1).unwrap(), 0);
        assert_eq!(store.expire(EXPIRES).unwrap(), 1);
        assert_eq!(
            store.counts(&first.agent).unwrap(),
            MailCounts { agent: 0, total: 1 }
        );
        assert_eq!(
            store.counts(&second.agent).unwrap(),
            MailCounts { agent: 1, total: 1 }
        );
        assert_eq!(store.expire(EXPIRES + 1).unwrap(), 1);
        assert_eq!(store.expire(EXPIRES + 1).unwrap(), 0);
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn expired_row_ids_cannot_delete_new_mail(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let pin = pin(ALIAS);
        store.insert_pin(&pin).unwrap();
        let mut mail = mail(&pin);
        let old_id = store.enqueue(&mail).unwrap();
        assert_eq!(store.expire(EXPIRES).unwrap(), 1);
        mail.message_id = OTHER_MESSAGE.into();
        mail.expires_ms += 1;
        let new_id = store.enqueue(&mail).unwrap();
        assert!(new_id > old_id);
        store.delete(old_id).unwrap();
        assert_eq!(
            store.queued(&pin.agent).unwrap(),
            vec![QueuedMail {
                id: new_id,
                mail,
                attempts: 0,
                admission: None,
                problem: None,
            }]
        );
    }

    #[test_case(false, true, false; "memory_generated_empty")]
    #[test_case(true, true, false; "sqlite_generated_empty")]
    #[test_case(false, false, false; "memory_chosen_empty")]
    #[test_case(true, false, false; "sqlite_chosen_empty")]
    #[test_case(false, true, true; "memory_generated_queued")]
    #[test_case(true, true, true; "sqlite_generated_queued")]
    fn prune_keeps_chosen_recent_and_queued_pins(sqlite: bool, generated: bool, queued: bool) {
        let (_temp, mut store) = store(sqlite);
        let mut pin = pin(ALIAS);
        pin.generated = generated;
        store.insert_pin(&pin).unwrap();
        if queued {
            store.enqueue(&mail(&pin)).unwrap();
        }
        assert_eq!(store.prune(NOW).unwrap(), 0);
        let pruned = generated && !queued;
        assert_eq!(store.prune(NOW + 1).unwrap(), usize::from(pruned));
        assert_eq!(store.pin(ALIAS).unwrap(), (!pruned).then_some(pin.clone()));
        store.expire(EXPIRES).unwrap();
        assert_eq!(
            store.prune(NOW + 1).unwrap(),
            usize::from(generated && queued)
        );
    }

    #[test_case(false; "memory")]
    #[test_case(true; "sqlite")]
    fn a_pin_keeps_the_session_that_held_it_last(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let pin = pin(ALIAS);
        store.insert_pin(&pin).unwrap();
        assert_eq!(store.holder(&pin.agent).unwrap(), None);
        let (first, last) = (SessionId::generate(), SessionId::generate());
        store.hold(&pin.agent, first).unwrap();
        store.hold(&pin.agent, last).unwrap();
        assert_eq!(store.holder(&pin.agent).unwrap(), Some(last));
    }

    #[test_case(PROBLEM, 1; "the_same_reason")]
    #[test_case(OTHER_PROBLEM, 2; "another_reason")]
    fn a_problem_changes_the_inbox_only_with_its_reason(next: &str, changes: usize) {
        let temp = tempdir().unwrap();
        let told = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&told);
        let mut store = SqliteMailStore::open(&StateDir::from_path(temp.path().to_owned()))
            .unwrap()
            .telling(Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed);
            }));
        let pin = pin(ALIAS);
        store.insert_pin(&pin).unwrap();
        let row = store.enqueue(&mail(&pin)).unwrap();
        told.store(0, Ordering::Relaxed);

        store.note_problem(row, PROBLEM).unwrap();
        store.note_problem(row, next).unwrap();

        assert_eq!(told.load(Ordering::Relaxed), changes);
    }

    #[test_case(AdmissionStatus::Queued; "queued")]
    #[test_case(AdmissionStatus::Held; "held")]
    fn sqlite_mail_survives_reopen(status: AdmissionStatus) {
        let temp = tempdir().unwrap();
        let state = StateDir::from_path(temp.path().to_owned());
        let pin = pin(ALIAS);
        let mail = mail(&pin);
        let mut store = SqliteMailStore::open(&state).unwrap();
        store.insert_pin(&pin).unwrap();
        let id = store.enqueue(&mail).unwrap();
        store.attempted(id).unwrap();
        drop(store);

        let mut reopened = SqliteMailStore::open(&state).unwrap();
        assert_eq!(reopened.pin(ALIAS).unwrap(), Some(pin.clone()));
        assert_eq!(reopened.enqueue(&mail).unwrap(), id);
        assert_eq!(
            reopened.queued(&pin.agent).unwrap(),
            vec![QueuedMail {
                id,
                mail,
                attempts: 1,
                admission: None,
                problem: None,
            }]
        );
        let token = SettlementToken {
            row: id,
            agent: pin.agent,
            nonce: SETTLEMENT_TOKEN.into(),
        };
        reopened
            .mark_admitted(
                id,
                &Admission {
                    status,
                    token: token.nonce.clone(),
                    admitted_ms: NOW,
                },
            )
            .unwrap();
        drop(reopened);
        let mut reopened = SqliteMailStore::open(&state).unwrap();
        assert_eq!(
            reopened.queued(&pin.agent).unwrap()[0]
                .admission
                .as_ref()
                .unwrap()
                .token,
            SETTLEMENT_TOKEN
        );
        assert_eq!(reopened.settle(&token, NOW).unwrap(), Settlement::Settled);
        drop(reopened);
        let mut reopened = SqliteMailStore::open(&state).unwrap();
        assert_eq!(
            reopened.settle(&token, NOW).unwrap(),
            Settlement::AlreadySettled
        );
        assert!(reopened.queued(&pin.agent).unwrap().is_empty());
    }
}
