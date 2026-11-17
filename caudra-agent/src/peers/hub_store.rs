use caudra_storage::{StateDir, id::AgentId, mail};

use super::hub::{AgentPin, MailCounts, MailStore, NewMail, QueuedMail};

pub struct SqliteMailStore {
    queue: mail::MailQueue,
}

impl SqliteMailStore {
    pub fn open(state: &StateDir) -> Result<Self, String> {
        Ok(Self {
            queue: mail::MailQueue::open(state).map_err(|error| error.to_string())?,
        })
    }
}

impl MailStore for SqliteMailStore {
    fn pin(&mut self, alias: &str) -> Result<Option<AgentPin>, String> {
        self.queue
            .pin(alias)
            .map(|pin| {
                pin.map(|pin| AgentPin {
                    agent: pin.agent,
                    alias: pin.alias,
                    node: pin.node,
                    origin_hub: pin.origin_hub,
                    generated: pin.generated,
                    created_ms: pin.created_ms,
                    seen_ms: pin.seen_ms,
                })
            })
            .map_err(|error| error.to_string())
    }

    fn insert_pin(&mut self, pin: &AgentPin) -> Result<(), String> {
        self.queue
            .insert_pin(&mail::AgentPin {
                agent: pin.agent,
                alias: pin.alias.clone(),
                node: pin.node.clone(),
                origin_hub: pin.origin_hub.clone(),
                generated: pin.generated,
                created_ms: pin.created_ms,
                seen_ms: pin.seen_ms,
            })
            .map_err(|error| error.to_string())
    }

    fn touch(&mut self, agent: &AgentId, seen_ms: u64) -> Result<(), String> {
        self.queue
            .touch(agent, seen_ms)
            .map_err(|error| error.to_string())
    }

    fn prune(&mut self, seen_before_ms: u64) -> Result<usize, String> {
        self.queue
            .prune(seen_before_ms)
            .map_err(|error| error.to_string())
    }

    fn queued_id(&mut self, sender_route: &str, message_id: &str) -> Result<Option<i64>, String> {
        self.queue
            .queued_id(sender_route, message_id)
            .map_err(|error| error.to_string())
    }

    fn enqueue(&mut self, mail: &NewMail) -> Result<i64, String> {
        self.queue
            .enqueue(&mail::NewMail {
                agent: mail.agent,
                sender_route: mail.sender_route.clone(),
                message_id: mail.message_id.clone(),
                delivery: mail.delivery.clone(),
                created_ms: mail.created_ms,
                expires_ms: mail.expires_ms,
            })
            .map_err(|error| error.to_string())
    }

    fn queued(&mut self, agent: &AgentId) -> Result<Vec<QueuedMail>, String> {
        self.queue
            .queued(agent)
            .map(|queue| {
                queue
                    .into_iter()
                    .map(|queued| QueuedMail {
                        id: queued.id,
                        mail: NewMail {
                            agent: queued.mail.agent,
                            sender_route: queued.mail.sender_route,
                            message_id: queued.mail.message_id,
                            delivery: queued.mail.delivery,
                            created_ms: queued.mail.created_ms,
                            expires_ms: queued.mail.expires_ms,
                        },
                        attempts: queued.attempts,
                    })
                    .collect()
            })
            .map_err(|error| error.to_string())
    }

    fn attempted(&mut self, id: i64) -> Result<(), String> {
        self.queue.attempted(id).map_err(|error| error.to_string())
    }

    fn delete(&mut self, id: i64) -> Result<(), String> {
        self.queue.delete(id).map_err(|error| error.to_string())
    }

    fn expire(&mut self, now_ms: u64) -> Result<usize, String> {
        self.queue.expire(now_ms).map_err(|error| error.to_string())
    }

    fn counts(&mut self, agent: &AgentId) -> Result<MailCounts, String> {
        self.queue
            .counts(agent)
            .map(|counts| MailCounts {
                agent: counts.agent,
                total: counts.total,
            })
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use caudra_storage::{StateDir, id::AgentId};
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
        }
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
    fn dedup_keeps_original_mail_and_attempts_in_id_order(sqlite: bool) {
        let (_temp, mut store) = store(sqlite);
        let first = pin(ALIAS);
        let second = pin(OTHER_ALIAS);
        store.insert_pin(&first).unwrap();
        store.insert_pin(&second).unwrap();
        let first_mail = mail(&first);
        let first_id = store.enqueue(&first_mail).unwrap();
        store.attempted(first_id).unwrap();
        let mut duplicate = mail(&second);
        duplicate.delivery = OTHER_DELIVERY.into();
        duplicate.expires_ms += 1;
        assert_eq!(store.enqueue(&duplicate).unwrap(), first_id);
        assert_eq!(store.queued_id(ROUTE, MESSAGE).unwrap(), Some(first_id));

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
                    attempts: 1
                },
                QueuedMail {
                    id: second_id,
                    mail: other_message,
                    attempts: 0
                },
                QueuedMail {
                    id: third_id,
                    mail: other_sender,
                    attempts: 0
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
        assert_eq!(store.queued_id(ROUTE, OTHER_MESSAGE).unwrap(), None);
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

    #[test]
    fn sqlite_mail_survives_reopen() {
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
                attempts: 1
            }]
        );
        reopened.delete(id).unwrap();
        drop(reopened);
        let mut reopened = SqliteMailStore::open(&state).unwrap();
        assert!(reopened.queued(&pin.agent).unwrap().is_empty());
    }
}
