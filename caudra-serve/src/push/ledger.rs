//! What each device was pushed of late, so an app that missed pushes, as a
//! phone offline for hours does, fetches them from
//! `GET /api/devices/self/push/missed`. Each alert carries a `seq` taken
//! from the wall clock's microseconds and kept growing, so it grows across
//! restarts too. The log lives in memory only: a restart empties it, as it
//! does the digests, and the app's home still lists every session.
//!
//! An ask is resolved once its session leaves the wait it was about, or
//! asks again. A finished turn, an error and a digest never are.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jiff::Timestamp;
use serde::Serialize;

use super::Registration;
use super::triggers::{Alert, KEEP_FOR, Subject};
use crate::devices::DeviceId;

/// The newest alerts each device's log keeps.
pub(super) const MAX_LOGGED_PER_DEVICE: usize = 64;

/// What orders a pushed alert: `seq`, and `at`, when it was raised, in Unix
/// seconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(super) struct Stamp {
    pub seq: u64,
    pub at: i64,
}

/// What an ask waits on, which ends apart from the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Wait {
    /// The session's answer, or the inbox's review.
    Answer,
    /// A browser tab a run stopped in for the user.
    Browser,
}

impl Wait {
    fn of(alert: Alert) -> Option<Self> {
        match alert {
            Alert::Permission | Alert::Question | Alert::Plan | Alert::Secret | Alert::Review => {
                Some(Self::Answer)
            }
            Alert::Browser => Some(Self::Browser),
            Alert::Finished | Alert::Failed => None,
        }
    }
}

/// An alert as it was raised, in the order the ledger heard of it among
/// the waits that ended, which settles one pushed after its wait ended.
pub(super) struct Raised {
    order: u64,
    pub(super) at: Timestamp,
}

/// What a logged alert tells of.
#[derive(Clone)]
pub(super) enum About {
    Alert {
        subject: Subject,
        alert: Alert,
        order: u64,
    },
    Digest,
}

impl About {
    pub(super) fn alert(subject: Subject, alert: Alert, raised: &Raised) -> Self {
        Self::Alert {
            subject,
            alert,
            order: raised.order,
        }
    }
}

/// The waits of a subject that ended, as the last order each covers.
#[derive(Default)]
struct Settled {
    answer: u64,
    browser: u64,
    /// When it last changed, in Unix seconds.
    at: i64,
}

impl Settled {
    fn through(&self, wait: Wait) -> u64 {
        match wait {
            Wait::Answer => self.answer,
            Wait::Browser => self.browser,
        }
    }
}

struct Entry {
    stamp: Stamp,
    about: About,
    payload: Arc<[u8]>,
}

/// One device's alerts, oldest first, for the endpoint they were pushed to.
struct Log {
    endpoint: String,
    entries: VecDeque<Entry>,
}

impl Log {
    fn new(endpoint: &str) -> Self {
        Self {
            endpoint: endpoint.to_owned(),
            entries: VecDeque::new(),
        }
    }

    fn evict(&mut self, now: Timestamp) {
        while self.entries.len() > MAX_LOGGED_PER_DEVICE
            || self
                .entries
                .front()
                .is_some_and(|entry| aged(entry.stamp.at, now))
        {
            self.entries.pop_front();
        }
    }
}

/// What a device missed after its cursor.
pub(super) struct Missed {
    /// The newest `seq` logged for the device, or the clock's when none is.
    pub cursor: u64,
    pub alerts: Vec<MissedAlert>,
}

pub(super) struct MissedAlert {
    pub stamp: Stamp,
    pub resolved: bool,
    pub payload: Arc<[u8]>,
}

#[derive(Default)]
pub(super) struct Ledger(Mutex<Book>);

impl Ledger {
    pub(super) fn book(&self) -> MutexGuard<'_, Book> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Stamping an alert and logging it go under one lock, so no cursor
/// handed out passes an alert logged after it.
#[derive(Default)]
pub(super) struct Book {
    clock: u64,
    order: u64,
    logs: HashMap<DeviceId, Log>,
    settled: HashMap<Subject, Settled>,
}

impl Book {
    /// Notes `alert` of `subject` raised at `at`. An ask settles the asks of
    /// its subject raised before it.
    pub(super) fn raise(&mut self, subject: &Subject, alert: Alert, at: Timestamp) -> Raised {
        self.order += 1;
        if Wait::of(alert).is_some() {
            let before = self.order - 1;
            let settled = self.settled(subject, at);
            settled.answer = before;
            settled.browser = before;
        }
        Raised {
            order: self.order,
            at,
        }
    }

    /// Settles the asks of `subject` about `wait` raised so far, as that
    /// wait ended at `now`.
    pub(super) fn settle(&mut self, subject: &Subject, wait: Wait, now: Timestamp) {
        self.order += 1;
        let order = self.order;
        let settled = self.settled(subject, now);
        match wait {
            Wait::Answer => settled.answer = order,
            Wait::Browser => settled.browser = order,
        }
    }

    fn settled(&mut self, subject: &Subject, now: Timestamp) -> &mut Settled {
        self.settled.retain(|_, settled| !aged(settled.at, now));
        let settled = self.settled.entry(subject.clone()).or_default();
        settled.at = now.as_second();
        settled
    }

    /// The next `seq`, past every one handed out and no less than `now` in
    /// microseconds, for an alert raised at `at`.
    pub(super) fn stamp(&mut self, at: Timestamp, now: Timestamp) -> Stamp {
        self.clock = (self.clock + 1).max(micros(now));
        Stamp {
            seq: self.clock,
            at: at.as_second(),
        }
    }

    /// The `seq` every later alert's passes.
    fn cursor(&mut self, now: Timestamp) -> u64 {
        self.clock = self.clock.max(micros(now));
        self.clock
    }

    /// Logs `payload`, stamped `stamp`, as pushed to `device` at `endpoint`.
    /// A new endpoint starts the device's log over.
    pub(super) fn record(
        &mut self,
        device: &DeviceId,
        endpoint: &str,
        stamp: &Stamp,
        about: About,
        payload: Arc<[u8]>,
        now: Timestamp,
    ) {
        let log = self
            .logs
            .entry(device.clone())
            .or_insert_with(|| Log::new(endpoint));
        if log.endpoint != endpoint {
            *log = Log::new(endpoint);
        }
        log.entries.push_back(Entry {
            stamp: stamp.clone(),
            about,
            payload,
        });
        log.evict(now);
    }

    /// Drops the log of each device that no longer holds the push
    /// subscription its alerts went to.
    pub(super) fn keep(&mut self, subscribed: &[(DeviceId, Registration)]) {
        self.logs.retain(|device, log| {
            subscribed
                .iter()
                .any(|(id, registration)| id == device && registration.endpoint == log.endpoint)
        });
    }

    /// What `device`, subscribed at `endpoint`, was pushed after `after`,
    /// oldest first. Without `after`, only the cursor, so an app starts
    /// from now.
    pub(super) fn missed(
        &mut self,
        device: &DeviceId,
        endpoint: Option<&str>,
        after: Option<u64>,
        now: Timestamp,
    ) -> Missed {
        if self
            .logs
            .get(device)
            .is_some_and(|log| Some(log.endpoint.as_str()) != endpoint)
        {
            self.logs.remove(device);
        }
        if let Some(log) = self.logs.get_mut(device) {
            log.evict(now);
        }
        let newest = self
            .logs
            .get(device)
            .and_then(|log| log.entries.back())
            .map(|entry| entry.stamp.seq);
        let cursor = newest.unwrap_or_else(|| self.cursor(now));
        let alerts = match (after, self.logs.get(device)) {
            (Some(after), Some(log)) => log
                .entries
                .iter()
                .filter(|entry| entry.stamp.seq > after)
                .map(|entry| MissedAlert {
                    stamp: entry.stamp.clone(),
                    resolved: self.resolved(&entry.about),
                    payload: Arc::clone(&entry.payload),
                })
                .collect(),
            _ => Vec::new(),
        };
        Missed { cursor, alerts }
    }

    fn resolved(&self, about: &About) -> bool {
        let About::Alert {
            subject,
            alert,
            order,
        } = about
        else {
            return false;
        };
        Wait::of(*alert).is_some_and(|wait| {
            self.settled
                .get(subject)
                .is_some_and(|settled| *order <= settled.through(wait))
        })
    }
}

fn micros(now: Timestamp) -> u64 {
    u64::try_from(now.as_microsecond()).unwrap_or_default()
}

/// Whether something of `at`, in Unix seconds, is past [`KEEP_FOR`] at `now`.
fn aged(at: i64, now: Timestamp) -> bool {
    u64::try_from(now.as_second().saturating_sub(at)).is_ok_and(|age| age >= KEEP_FOR.as_secs())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_storage::id::SessionId;
    use jiff::{SignedDuration, Timestamp};
    use test_case::test_case;

    use super::{About, Book, MAX_LOGGED_PER_DEVICE, Wait};
    use crate::devices::DeviceId;
    use crate::push::triggers::{Alert, KEEP_FOR, Subject};
    use crate::push::{PushKind, Registration};

    const NOW_SECONDS: i64 = 1_795_000_000;
    const ENDPOINT: &str = "https://push.example.test/one";
    const OTHER_ENDPOINT: &str = "https://push.example.test/other";
    const NODE: &str = "self";
    const DEVICE_BYTES: usize = 16;
    const ONE_DEVICE: u8 = 1;
    const OTHER_DEVICE: u8 = 2;
    const PAYLOADS: [&[u8]; 3] = [br#"{"n":0}"#, br#"{"n":1}"#, br#"{"n":2}"#];

    fn now() -> Timestamp {
        Timestamp::from_second(NOW_SECONDS).unwrap()
    }

    fn device(fill: u8) -> DeviceId {
        DeviceId::try_from(URL_SAFE_NO_PAD.encode([fill; DEVICE_BYTES])).unwrap()
    }

    fn session() -> Subject {
        Subject::Session {
            node: NODE.to_owned(),
            session: SessionId::generate(),
        }
    }

    fn registration(endpoint: &str) -> Registration {
        Registration {
            endpoint: endpoint.to_owned(),
            p256dh: String::new(),
            auth: String::new(),
            kind: PushKind::UnifiedPush,
            browser: false,
            live: None,
        }
    }

    /// Raises `alert` of `subject` and logs it for `device` at `now`.
    fn push(book: &mut Book, device: &DeviceId, subject: &Subject, alert: Alert, payload: &[u8]) {
        let raised = book.raise(subject, alert, now());
        let stamp = book.stamp(raised.at, now());
        let about = About::alert(subject.clone(), alert, &raised);
        book.record(device, ENDPOINT, &stamp, about, payload.into(), now());
    }

    /// Each alert `device` missed after `after`, as `(seq, resolved)`.
    fn missed(book: &mut Book, device: &DeviceId, after: u64) -> Vec<(u64, bool)> {
        book.missed(device, Some(ENDPOINT), Some(after), now())
            .alerts
            .into_iter()
            .map(|alert| (alert.stamp.seq, alert.resolved))
            .collect()
    }

    #[test]
    fn ledger_lists_what_a_device_missed_after_its_cursor_in_order() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let subject = session();
        for payload in PAYLOADS {
            push(&mut book, &one, &subject, Alert::Finished, payload);
        }

        let start = book.missed(&one, Some(ENDPOINT), None, now());
        let all = book.missed(&one, Some(ENDPOINT), Some(0), now());
        let after_first = book.missed(&one, Some(ENDPOINT), Some(all.alerts[0].stamp.seq), now());

        assert!(start.alerts.is_empty());
        assert_eq!(start.cursor, all.alerts[PAYLOADS.len() - 1].stamp.seq);
        assert_eq!(all.cursor, start.cursor);
        let payloads: Vec<&[u8]> = all.alerts.iter().map(|alert| &*alert.payload).collect();
        assert_eq!(payloads, PAYLOADS);
        assert!(
            all.alerts
                .windows(2)
                .all(|pair| pair[0].stamp.seq < pair[1].stamp.seq)
        );
        assert!(all.alerts.iter().all(|alert| alert.stamp.at == NOW_SECONDS));
        assert_eq!(after_first.alerts.len(), PAYLOADS.len() - 1);
        assert!(missed(&mut book, &device(OTHER_DEVICE), 0).is_empty());
    }

    #[test_case(SignedDuration::ZERO ; "same_microsecond")]
    #[test_case(SignedDuration::from_hours(-1) ; "clock_stepped_back")]
    #[test_case(SignedDuration::from_hours(1) ; "clock_moved_on")]
    fn ledger_seq_always_grows(step: SignedDuration) {
        let mut book = Book::default();
        let first = book.stamp(now(), now());
        let cursor = book.cursor(now() + step);

        let next = book.stamp(now(), now() + step);

        assert_eq!(first.seq, u64::try_from(now().as_microsecond()).unwrap());
        assert!(cursor >= first.seq);
        assert!(next.seq > cursor);
    }

    #[test]
    fn ledger_cursor_without_alerts_is_the_clock() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);

        let fresh = book.missed(&one, Some(ENDPOINT), Some(0), now());
        let stamp = book.stamp(now(), now());

        assert!(fresh.alerts.is_empty());
        assert!(fresh.cursor >= u64::try_from(now().as_microsecond()).unwrap());
        assert!(stamp.seq > fresh.cursor);
    }

    #[test]
    fn ledger_keeps_the_newest_alerts_of_a_device() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let subject = session();
        for _ in 0..=MAX_LOGGED_PER_DEVICE {
            push(&mut book, &one, &subject, Alert::Finished, PAYLOADS[0]);
        }

        let kept = missed(&mut book, &one, 0);

        assert_eq!(kept.len(), MAX_LOGGED_PER_DEVICE);
        assert_eq!(
            book.missed(&one, Some(ENDPOINT), None, now()).cursor,
            kept[MAX_LOGGED_PER_DEVICE - 1].0
        );
    }

    #[test_case(SignedDuration::from_secs(1), 1 ; "kept_within_a_day")]
    #[test_case(SignedDuration::ZERO, 0 ; "dropped_after_a_day")]
    fn ledger_drops_alerts_past_a_day(short_of_a_day: SignedDuration, kept: usize) {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        push(&mut book, &one, &session(), Alert::Finished, PAYLOADS[0]);
        let later = now() + SignedDuration::try_from(KEEP_FOR).unwrap() - short_of_a_day;

        let left = book.missed(&one, Some(ENDPOINT), Some(0), later);

        assert_eq!(left.alerts.len(), kept);
    }

    #[derive(Clone, Copy)]
    enum Then {
        Nothing,
        LeftTheWait,
        LeftABrowserWait,
        AskedAgain,
        Finished,
        OtherSessionLeft,
    }

    #[test_case(Alert::Permission, Then::Nothing, false ; "open_ask")]
    #[test_case(Alert::Permission, Then::LeftTheWait, true ; "answered_ask")]
    #[test_case(Alert::Question, Then::AskedAgain, true ; "ask_superseded")]
    #[test_case(Alert::Plan, Then::LeftABrowserWait, false ; "browser_wait_ends_no_answer_wait")]
    #[test_case(Alert::Browser, Then::LeftABrowserWait, true ; "browser_wait_ended")]
    #[test_case(Alert::Secret, Then::Finished, false ; "a_finish_alone_resolves_nothing")]
    #[test_case(Alert::Permission, Then::OtherSessionLeft, false ; "another_session_answered")]
    #[test_case(Alert::Finished, Then::LeftTheWait, false ; "finish_never_resolves")]
    #[test_case(Alert::Failed, Then::AskedAgain, false ; "failure_never_resolves")]
    fn ledger_resolves_asks_whose_wait_ended(alert: Alert, then: Then, resolved: bool) {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let subject = session();
        push(&mut book, &one, &subject, alert, PAYLOADS[0]);

        match then {
            Then::Nothing => {}
            Then::LeftTheWait => book.settle(&subject, Wait::Answer, now()),
            Then::LeftABrowserWait => book.settle(&subject, Wait::Browser, now()),
            Then::AskedAgain => push(&mut book, &one, &subject, Alert::Permission, PAYLOADS[1]),
            Then::Finished => push(&mut book, &one, &subject, Alert::Finished, PAYLOADS[1]),
            Then::OtherSessionLeft => book.settle(&session(), Wait::Answer, now()),
        }

        let listed = missed(&mut book, &one, 0);
        assert_eq!(listed[0].1, resolved);
        assert!(listed[1..].iter().all(|(_, resolved)| !resolved));
    }

    /// An ask is logged once its push is encoded, which may come after its
    /// session already moved on.
    #[test_case(true ; "wait_ended_before_it_was_logged")]
    #[test_case(false ; "asked_after_the_wait_ended")]
    fn ledger_settles_by_when_an_ask_was_raised(raised_first: bool) {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let subject = session();
        let raised = if raised_first {
            let raised = book.raise(&subject, Alert::Permission, now());
            book.settle(&subject, Wait::Answer, now());
            raised
        } else {
            book.settle(&subject, Wait::Answer, now());
            book.raise(&subject, Alert::Permission, now())
        };

        let stamp = book.stamp(raised.at, now());
        let about = About::alert(subject, Alert::Permission, &raised);
        book.record(&one, ENDPOINT, &stamp, about, PAYLOADS[0].into(), now());

        assert_eq!(missed(&mut book, &one, 0), [(stamp.seq, raised_first)]);
    }

    #[test]
    fn ledger_digests_are_never_resolved() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let stamp = book.stamp(now(), now());
        book.record(
            &one,
            ENDPOINT,
            &stamp,
            About::Digest,
            PAYLOADS[0].into(),
            now(),
        );
        book.settle(&session(), Wait::Answer, now());

        assert_eq!(missed(&mut book, &one, 0), [(stamp.seq, false)]);
    }

    #[derive(Clone, Copy)]
    enum Forget {
        Unsubscribed,
        Resubscribed,
        Kept,
    }

    #[test_case(Forget::Unsubscribed, 0 ; "push_registration_forgotten_or_signed_out")]
    #[test_case(Forget::Resubscribed, 0 ; "new_endpoint")]
    #[test_case(Forget::Kept, 1 ; "still_subscribed")]
    fn ledger_drops_a_log_with_its_subscription(forget: Forget, kept: usize) {
        let mut book = Book::default();
        let (one, other) = (device(ONE_DEVICE), device(OTHER_DEVICE));
        push(&mut book, &one, &session(), Alert::Finished, PAYLOADS[0]);
        push(&mut book, &other, &session(), Alert::Finished, PAYLOADS[0]);

        let subscribed = match forget {
            Forget::Unsubscribed => {
                vec![(other.clone(), registration(ENDPOINT))]
            }
            Forget::Resubscribed => vec![(one.clone(), registration(OTHER_ENDPOINT))],
            Forget::Kept => vec![(one.clone(), registration(ENDPOINT))],
        };
        book.keep(&subscribed);

        assert_eq!(missed(&mut book, &one, 0).len(), kept);
        if matches!(forget, Forget::Unsubscribed) {
            assert_eq!(missed(&mut book, &other, 0).len(), 1);
        }
    }

    #[test_case(None ; "no_subscription")]
    #[test_case(Some(OTHER_ENDPOINT) ; "another_subscription")]
    fn ledger_answers_nothing_logged_for_an_older_subscription(endpoint: Option<&str>) {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        push(&mut book, &one, &session(), Alert::Finished, PAYLOADS[0]);

        let answered = book.missed(&one, endpoint, Some(0), now());

        assert!(answered.alerts.is_empty());
        assert!(missed(&mut book, &one, 0).is_empty());
    }

    #[test]
    fn ledger_record_for_a_new_endpoint_starts_over() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        push(&mut book, &one, &session(), Alert::Finished, PAYLOADS[0]);
        let stamp = book.stamp(now(), now());

        book.record(
            &one,
            OTHER_ENDPOINT,
            &stamp,
            About::Digest,
            Arc::from(PAYLOADS[1]),
            now(),
        );

        let listed = book.missed(&one, Some(OTHER_ENDPOINT), Some(0), now());
        assert_eq!(listed.alerts.len(), 1);
        assert_eq!(&*listed.alerts[0].payload, PAYLOADS[1]);
    }
}
