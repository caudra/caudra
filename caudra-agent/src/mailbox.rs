use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, Weak};

use caudra_providers::Message;
use caudra_storage::id::SessionId;
use event_listener::Event;
use thiserror::Error;

const MAILBOX_CAPACITY: usize = 100;

static MAILBOXES: LazyLock<Mutex<HashMap<SessionId, Weak<Mutex<State>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Default)]
struct State {
    pending: VecDeque<Message>,
    wake: bool,
    woken: Event,
}

#[derive(Debug, Error)]
#[error("session not live: {0}")]
pub struct MailboxError(SessionId);

#[derive(Clone)]
pub struct SessionMailbox {
    session_id: SessionId,
    state: Arc<Mutex<State>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SessionMailbox {
    pub fn register(session_id: SessionId) -> Self {
        let mut mailboxes = lock(&MAILBOXES);
        if let Some(state) = mailboxes.get(&session_id).and_then(Weak::upgrade) {
            return Self { session_id, state };
        }

        let state = Arc::new(Mutex::new(State::default()));
        mailboxes.insert(session_id, Arc::downgrade(&state));
        Self { session_id, state }
    }

    pub fn notify(session_id: SessionId, text: String, wake: bool) -> Result<(), MailboxError> {
        let mailbox = {
            let mut mailboxes = lock(&MAILBOXES);
            let Some(state) = mailboxes.get(&session_id).and_then(Weak::upgrade) else {
                mailboxes.remove(&session_id);
                return Err(MailboxError(session_id));
            };
            Self { session_id, state }
        };
        let mut state = lock(&mailbox.state);
        if state.pending.len() == MAILBOX_CAPACITY {
            state.pending.pop_front();
        }
        state.pending.push_back(Message::observation(text));
        state.wake |= wake;
        if wake {
            state.woken.notify(usize::MAX);
        }
        Ok(())
    }

    pub fn drain(&self) -> Vec<Message> {
        let mut state = lock(&self.state);
        state.wake = false;
        state.pending.drain(..).collect()
    }

    pub fn claim_wake(&self) -> Vec<Message> {
        let mut state = lock(&self.state);
        if !state.wake {
            return Vec::new();
        }
        state.wake = false;
        state.pending.drain(..).collect()
    }

    /// Whether a wake waits, left for [`Self::claim_wake`]: a session with one is not settled.
    pub fn wake_pending(&self) -> bool {
        lock(&self.state).wake
    }

    /// Resolves once a wake waits, at once when one already does.
    pub async fn woken(&self) {
        loop {
            let listener = {
                let state = lock(&self.state);
                if state.wake {
                    return;
                }
                state.woken.listen()
            };
            listener.await;
        }
    }
}

impl Drop for SessionMailbox {
    fn drop(&mut self) {
        if Arc::strong_count(&self.state) != 1 {
            return;
        }
        let weak = Arc::downgrade(&self.state);
        let mut mailboxes = lock(&MAILBOXES);
        if Arc::strong_count(&self.state) == 1
            && mailboxes
                .get(&self.session_id)
                .is_some_and(|registered| registered.ptr_eq(&weak))
        {
            mailboxes.remove(&self.session_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use test_case::test_case;

    use super::*;

    fn text(message: &Message) -> &str {
        message.user_text().unwrap()
    }

    #[test]
    fn notifications_drain_in_order_and_clear_wake() {
        let id = SessionId::generate();
        let mailbox = SessionMailbox::register(id);
        SessionMailbox::notify(id, "first".into(), true).unwrap();
        SessionMailbox::notify(id, "second".into(), true).unwrap();

        let messages = mailbox.drain();
        assert_eq!(
            messages.iter().map(text).collect::<Vec<_>>(),
            ["first", "second"]
        );
        assert!(messages.iter().all(Message::is_observation));
        assert!(mailbox.claim_wake().is_empty());
    }

    #[test]
    fn quiet_notifications_do_not_claim_a_wake() {
        let id = SessionId::generate();
        let mailbox = SessionMailbox::register(id);
        SessionMailbox::notify(id, "built".into(), false).unwrap();

        assert!(mailbox.claim_wake().is_empty());
        assert_eq!(mailbox.drain().len(), 1);
    }

    #[test]
    fn waking_notification_claims_all_pending_messages() {
        let id = SessionId::generate();
        let mailbox = SessionMailbox::register(id);
        SessionMailbox::notify(id, "quiet".into(), false).unwrap();
        SessionMailbox::notify(id, "wake".into(), true).unwrap();

        let messages = mailbox.claim_wake();
        assert_eq!(
            messages.iter().map(text).collect::<Vec<_>>(),
            ["quiet", "wake"]
        );
        assert!(mailbox.drain().is_empty());
    }

    #[test_case(false; "quiet")]
    #[test_case(true; "waking")]
    fn a_pending_wake_is_seen_without_being_claimed(wake: bool) {
        let id = SessionId::generate();
        let mailbox = SessionMailbox::register(id);
        SessionMailbox::notify(id, "built".into(), wake).unwrap();

        assert_eq!(mailbox.wake_pending(), wake);
        assert_eq!(mailbox.wake_pending(), wake);
        assert_eq!(mailbox.claim_wake().len(), usize::from(wake));
        assert!(!mailbox.wake_pending());
    }

    #[test]
    fn only_a_waking_notification_ends_the_wait_for_a_wake() {
        let id = SessionId::generate();
        let mailbox = SessionMailbox::register(id);
        let mut woken = Box::pin(mailbox.woken());
        assert!(smol::block_on(futures_lite::future::poll_once(&mut woken)).is_none());
        SessionMailbox::notify(id, "quiet".into(), false).unwrap();
        assert!(smol::block_on(futures_lite::future::poll_once(&mut woken)).is_none());
        SessionMailbox::notify(id, "wake".into(), true).unwrap();
        smol::block_on(woken);
        assert_eq!(mailbox.claim_wake().len(), 2);
    }

    #[test]
    fn notifications_drop_the_oldest_message_at_capacity() {
        let id = SessionId::generate();
        let mailbox = SessionMailbox::register(id);
        for index in 0..=MAILBOX_CAPACITY {
            SessionMailbox::notify(id, index.to_string(), false).unwrap();
        }

        let messages = mailbox.drain();
        assert_eq!(messages.len(), MAILBOX_CAPACITY);
        assert_eq!(text(&messages[0]), "1");
        assert_eq!(text(messages.last().unwrap()), MAILBOX_CAPACITY.to_string());
    }

    #[test]
    fn registrations_for_the_same_id_share_state() {
        let id = SessionId::generate();
        let first = SessionMailbox::register(id);
        let second = SessionMailbox::register(id);
        SessionMailbox::notify(id, "built".into(), false).unwrap();

        assert_eq!(second.drain().len(), 1);
        assert!(first.drain().is_empty());
    }

    #[test]
    fn dropping_the_last_registration_closes_the_mailbox() {
        let id = SessionId::generate();
        drop(SessionMailbox::register(id));

        assert!(!lock(&MAILBOXES).contains_key(&id));
        assert!(SessionMailbox::notify(id, "late".into(), false).is_err());
    }

    #[test]
    fn dropping_one_registration_keeps_the_shared_mailbox() {
        let id = SessionId::generate();
        let first = SessionMailbox::register(id);
        let second = SessionMailbox::register(id);

        drop(first);

        assert!(lock(&MAILBOXES).contains_key(&id));
        SessionMailbox::notify(id, "built".into(), false).unwrap();
        assert_eq!(second.drain().len(), 1);
    }

    #[test]
    fn stale_drop_does_not_remove_a_replacement() {
        let id = SessionId::generate();
        let stale = SessionMailbox::register(id);
        let replacement = SessionMailbox {
            session_id: id,
            state: Arc::new(Mutex::new(State::default())),
        };
        lock(&MAILBOXES).insert(id, Arc::downgrade(&replacement.state));

        drop(stale);
        SessionMailbox::notify(id, "built".into(), false).unwrap();

        assert_eq!(replacement.drain().len(), 1);
    }

    #[test]
    fn a_reparsed_id_addresses_the_same_mailbox() {
        let id = SessionId::generate();
        let reparsed: SessionId = id.to_string().parse().unwrap();
        let mailbox = SessionMailbox::register(id);
        SessionMailbox::notify(reparsed, "built".into(), false).unwrap();

        assert_eq!(mailbox.drain().len(), 1);
    }
}
