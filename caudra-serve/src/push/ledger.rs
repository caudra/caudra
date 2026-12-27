//! What each device was pushed of late, so an app that missed pushes, as a
//! phone offline for hours does, fetches them from
//! `GET /api/devices/self/push/missed`. Each alert carries a `seq` taken
//! from the wall clock's microseconds and kept growing. The server reserves
//! the `seq`s it hands out ahead in its state directory, so they grow across
//! a restart though the clock stepped back. The log lives in memory only: a
//! restart empties it, as it does the digests, and the app's home still
//! lists every session.
//!
//! A push is logged as it goes out, under the lock its `seq` is taken
//! under, for the subscription the device holds then. A device that holds
//! another subscription since starts its log over.
//!
//! An ask is resolved once its session leaves the wait it was about, or
//! asks again. A finished turn, an error and a digest never are.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::str;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use caudra_storage::private_file::{FileRevision, PrivateFile, PrivateFileError};
use jiff::Timestamp;
use serde::Serialize;
use tokio_util::sync::CancellationToken;

use super::triggers::{Alert, KEEP_FOR, Subject};
use super::vapid::KEY_DIRECTORY;
use super::{PushError, Registration};
use crate::devices::{DeviceId, Devices};

/// The newest alerts each device's log keeps.
pub(super) const MAX_LOGGED_PER_DEVICE: usize = 64;
const SEQ_FILE: &str = "seq";
/// A decimal `u64` takes 20 bytes.
const SEQ_FILE_LIMIT: usize = 64;
/// How far past the `seq` it hands out the server reserves at once, in
/// microseconds: an hour, so the file is written about once an hour.
const RESERVE_AHEAD: u64 = 60 * 60 * 1_000_000;
/// How far past the clock an app's cursor moves the clock, in
/// microseconds, so one that names a `seq` from before the clock stepped
/// back gets greater ones, and one that names a wild one cannot carry
/// every later `seq` far ahead.
const MAX_AFTER_AHEAD: u64 = KEEP_FOR.as_secs() * 1_000_000;
/// The subjects of asks kept before the ledger first drops those past
/// [`KEEP_FOR`].
const PRUNE_FROM: usize = 64;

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
    /// A browser tab or a desktop a run stopped in for the user.
    Browser,
}

impl Wait {
    fn of(alert: Alert) -> Option<Self> {
        match alert {
            Alert::Permission
            | Alert::Question
            | Alert::Plan
            | Alert::Secret
            | Alert::Provider
            | Alert::Quota
            | Alert::Review => Some(Self::Answer),
            Alert::Browser | Alert::Desktop => Some(Self::Browser),
            Alert::Finished | Alert::Failed | Alert::App => None,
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
    /// When its last ask was raised, in Unix seconds.
    asked: i64,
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

/// One device's alerts, oldest first, for the subscription generation they
/// were pushed to.
struct Log {
    generation: u64,
    entries: VecDeque<Entry>,
}

impl Log {
    fn new(generation: u64) -> Self {
        Self {
            generation,
            entries: VecDeque::new(),
        }
    }

    /// Drops the alerts raised past [`KEEP_FOR`] before `now`, wherever
    /// they sit, as one raised early may go out late, and then the oldest
    /// past [`MAX_LOGGED_PER_DEVICE`].
    fn evict(&mut self, now: Timestamp) {
        self.entries.retain(|entry| !aged(entry.stamp.at, now));
        let over = self.entries.len().saturating_sub(MAX_LOGGED_PER_DEVICE);
        self.entries.drain(..over);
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

/// Where one push goes, and what stops it.
pub(super) struct Recipient<'a> {
    pub devices: &'a Devices,
    pub device: &'a DeviceId,
    pub registration: &'a Registration,
    pub stop: &'a CancellationToken,
}

pub(super) struct Ledger(Mutex<Book>);

impl Ledger {
    /// Reads the `seq`s reserved in `state_dir`. Reads a file, so call it off
    /// the async runtime.
    pub(super) fn open(state_dir: &Path) -> Result<Self, PushError> {
        let file = PrivateFile::new(state_dir.join(KEY_DIRECTORY).join(SEQ_FILE), SEQ_FILE_LIMIT)?;
        let snapshot = file.load().map_err(|source| PushError::StoredSeq {
            path: file.path().to_owned(),
            source,
        })?;
        let through = snapshot.data.as_deref().map_or(0, |data| {
            reserved(data).unwrap_or_else(|| {
                tracing::warn!(path = %file.path().display(), "the push sequence file holds no number, so the clock starts it over");
                0
            })
        });
        Ok(Self(Mutex::new(Book {
            clock: through,
            reserve: Reserve {
                file: Some(file),
                revision: Some(snapshot.revision),
                through,
            },
            ..Book::default()
        })))
    }

    pub(super) fn book(&self) -> MutexGuard<'_, Book> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stamps the push `encode` makes for `to`, logs it and hands it back,
    /// unless it no longer goes out: its delivery was stopped, or the device
    /// no longer holds the subscription. Checked and logged under one lock,
    /// so a push is logged for the subscription it goes to, and only one
    /// that goes.
    pub(super) fn commit(
        &self,
        to: &Recipient<'_>,
        at: Timestamp,
        about: About,
        encode: impl FnOnce(&Stamp) -> Result<Vec<u8>, serde_json::Error>,
    ) -> Option<Arc<[u8]>> {
        let mut book = self.book();
        let now = Timestamp::now();
        if to.stop.is_cancelled() || !to.devices.has_push(to.device, to.registration, now) {
            return None;
        }
        let stamp = book.stamp(at, now);
        let payload: Arc<[u8]> = match encode(&stamp) {
            Ok(payload) => payload.into(),
            Err(error) => {
                tracing::error!(%error, device = %to.device, "could not encode a push");
                return None;
            }
        };
        let generation = to.registration.generation;
        book.record(
            to.device,
            generation,
            &stamp,
            about,
            Arc::clone(&payload),
            now,
        );
        Some(payload)
    }

    /// Drops the log of each device that no longer holds the subscription
    /// its alerts went to.
    pub(super) fn keep(&self, devices: &Devices, now: Timestamp) {
        let mut book = self.book();
        book.keep(&devices.push_registrations(now));
    }

    /// What `device` was pushed after `after` at the subscription it holds
    /// now, read under the lock pushes are logged under.
    pub(super) fn missed(
        &self,
        devices: &Devices,
        device: &DeviceId,
        after: Option<u64>,
        now: Timestamp,
    ) -> Missed {
        let mut book = self.book();
        let generation = devices
            .push_registration(device, now)
            .map(|registration| registration.generation);
        book.missed(device, generation, after, now)
    }
}

/// The `seq`s reserved in the state directory, which no stamp reaches.
#[derive(Default)]
struct Reserve {
    file: Option<PrivateFile>,
    revision: Option<FileRevision>,
    through: u64,
}

impl Reserve {
    /// Reserves every `seq` below `through`, writing it first.
    fn extend(&mut self, through: u64) {
        self.through = through;
        let Some(file) = &self.file else { return };
        if let Err(error) = write_reserve(file, &mut self.revision, through) {
            tracing::error!(path = %file.path().display(), %error, through, "could not reserve push sequence numbers, so a restart after the clock steps back may hand out smaller ones");
        }
    }
}

/// Writes `through` to `file`, over what another writer left there unless
/// that is greater.
fn write_reserve(
    file: &PrivateFile,
    revision: &mut Option<FileRevision>,
    through: u64,
) -> Result<(), PrivateFileError> {
    let expected = revision.clone().unwrap_or(FileRevision::Missing);
    match file.compare_exchange(&expected, Some(through.to_string().as_bytes())) {
        Err(PrivateFileError::Conflict) => {
            let snapshot = file.load()?;
            let through = snapshot
                .data
                .as_deref()
                .and_then(reserved)
                .map_or(through, |stored| stored.max(through));
            *revision = Some(
                file.compare_exchange(&snapshot.revision, Some(through.to_string().as_bytes()))?,
            );
        }
        written => *revision = Some(written?),
    }
    Ok(())
}

fn reserved(data: &[u8]) -> Option<u64> {
    str::from_utf8(data).ok()?.trim().parse().ok()
}

/// Stamping an alert and logging it go under one lock, so no cursor
/// handed out passes an alert logged after it.
#[derive(Default)]
pub(super) struct Book {
    clock: u64,
    reserve: Reserve,
    order: u64,
    logs: HashMap<DeviceId, Log>,
    /// The subjects asks were raised of within [`KEEP_FOR`], at least.
    settled: HashMap<Subject, Settled>,
    /// How many subjects `settled` holds before it next drops the aged.
    prune_at: usize,
}

impl Book {
    /// Notes `alert` of `subject` raised at `at`. An ask settles the asks of
    /// its subject raised before it.
    pub(super) fn raise(&mut self, subject: &Subject, alert: Alert, at: Timestamp) -> Raised {
        self.order += 1;
        if Wait::of(alert).is_some() {
            let before = self.order - 1;
            self.prune(at);
            let settled = self.settled.entry(subject.clone()).or_default();
            settled.answer = before;
            settled.browser = before;
            settled.asked = at.as_second();
        }
        Raised {
            order: self.order,
            at,
        }
    }

    /// Settles the asks of `subject` about `wait` raised so far, as that
    /// wait ended. A subject no ask was raised of has none to settle.
    pub(super) fn settle(&mut self, subject: &Subject, wait: Wait) {
        let Some(settled) = self.settled.get_mut(subject) else {
            return;
        };
        self.order += 1;
        match wait {
            Wait::Answer => settled.answer = self.order,
            Wait::Browser => settled.browser = self.order,
        }
    }

    /// Drops the subjects whose last ask was raised past [`KEEP_FOR`] before
    /// `now`, whose alerts every log dropped, once there are twice as many
    /// as after the last time.
    fn prune(&mut self, now: Timestamp) {
        if self.settled.len() < self.prune_at {
            return;
        }
        self.settled.retain(|_, settled| !aged(settled.asked, now));
        self.prune_at = (self.settled.len() * 2).max(PRUNE_FROM);
    }

    /// Moves the clock to `seq`, reserving ahead first once it reaches what
    /// was reserved.
    fn advance(&mut self, seq: u64) -> u64 {
        if seq >= self.reserve.through {
            self.reserve.extend(seq.saturating_add(RESERVE_AHEAD));
        }
        self.clock = seq;
        seq
    }

    /// The next `seq`, past every one handed out and no less than `now` in
    /// microseconds, for an alert raised at `at`.
    fn stamp(&mut self, at: Timestamp, now: Timestamp) -> Stamp {
        let seq = (self.clock + 1).max(micros(now));
        Stamp {
            seq: self.advance(seq),
            at: at.as_second(),
        }
    }

    /// The `seq` every later alert's passes.
    fn cursor(&mut self, now: Timestamp) -> u64 {
        self.advance(self.clock.max(micros(now)))
    }

    /// Logs `payload`, stamped `stamp`, as pushed to `device` at the
    /// subscription of `generation`, which the device holds now. Another
    /// generation starts the device's log over.
    fn record(
        &mut self,
        device: &DeviceId,
        generation: u64,
        stamp: &Stamp,
        about: About,
        payload: Arc<[u8]>,
        now: Timestamp,
    ) {
        let log = self
            .logs
            .entry(device.clone())
            .or_insert_with(|| Log::new(generation));
        if log.generation != generation {
            *log = Log::new(generation);
        }
        log.entries.push_back(Entry {
            stamp: stamp.clone(),
            about,
            payload,
        });
        log.evict(now);
    }

    /// Drops the log of each device that holds none of `subscribed` now.
    fn keep(&mut self, subscribed: &[(DeviceId, Registration)]) {
        self.logs.retain(|device, log| {
            subscribed
                .iter()
                .any(|(id, registration)| id == device && registration.generation == log.generation)
        });
    }

    /// What `device`, subscribed now under `generation`, was pushed after
    /// `after`, oldest first. Without `after`, only the cursor, so an app
    /// starts from now. An `after` past the clock moves it, as far as
    /// [`MAX_AFTER_AHEAD`] past `now`.
    fn missed(
        &mut self,
        device: &DeviceId,
        generation: Option<u64>,
        after: Option<u64>,
        now: Timestamp,
    ) -> Missed {
        if self
            .logs
            .get(device)
            .is_some_and(|log| Some(log.generation) != generation)
        {
            self.logs.remove(device);
        }
        if let Some(after) = after {
            let trusted = after.min(micros(now).saturating_add(MAX_AFTER_AHEAD));
            if trusted > self.clock {
                self.advance(trusted);
            }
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

/// The fields every logged push carries, and values tests stamp them with.
#[cfg(test)]
pub(super) mod wire {
    pub const SEQ_FIELD: &str = "seq";
    pub const AT_FIELD: &str = "at";
    pub const ALERT_FIELD: &str = "alert";
    pub const SEQ: u64 = 1_795_000_000_000_000;
    pub const AT: i64 = 1_795_000_000;
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use caudra_storage::id::SessionId;
    use jiff::{SignedDuration, Timestamp};
    use test_case::test_case;

    use super::{About, Book, MAX_AFTER_AHEAD, MAX_LOGGED_PER_DEVICE, PRUNE_FROM, Wait};
    use crate::devices::DeviceId;
    use crate::node::SELF_NODE;
    use crate::push::triggers::{Alert, KEEP_FOR, Subject};
    use crate::push::{PushKind, Registration};

    const NOW_SECONDS: i64 = 1_795_000_000;
    const ENDPOINT: &str = "https://push.example.test/one";
    const GENERATION: u64 = 1;
    const NEWER_GENERATION: u64 = 2;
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
            node: SELF_NODE.to_owned(),
            session: SessionId::generate(),
        }
    }

    fn registration(generation: u64) -> Registration {
        Registration {
            endpoint: ENDPOINT.to_owned(),
            p256dh: String::new(),
            auth: String::new(),
            kind: PushKind::UnifiedPush,
            browser: false,
            live: None,
            generation,
        }
    }

    /// Raises `alert` of `subject` at `at` and logs it for `device`.
    fn push_at(
        book: &mut Book,
        device: &DeviceId,
        subject: &Subject,
        alert: Alert,
        at: Timestamp,
    ) -> u64 {
        let raised = book.raise(subject, alert, at);
        let stamp = book.stamp(raised.at, now());
        let about = About::alert(subject.clone(), alert, &raised);
        book.record(device, GENERATION, &stamp, about, PAYLOADS[0].into(), now());
        stamp.seq
    }

    /// Raises `alert` of `subject` and logs `payload` for `device` at `now`.
    fn push(book: &mut Book, device: &DeviceId, subject: &Subject, alert: Alert, payload: &[u8]) {
        let raised = book.raise(subject, alert, now());
        let stamp = book.stamp(raised.at, now());
        let about = About::alert(subject.clone(), alert, &raised);
        book.record(device, GENERATION, &stamp, about, payload.into(), now());
    }

    /// Each alert `device` missed after `after`, as `(seq, resolved)`.
    fn missed(book: &mut Book, device: &DeviceId, after: u64) -> Vec<(u64, bool)> {
        book.missed(device, Some(GENERATION), Some(after), now())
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

        let start = book.missed(&one, Some(GENERATION), None, now());
        let all = book.missed(&one, Some(GENERATION), Some(0), now());
        let after_first = book.missed(&one, Some(GENERATION), Some(all.alerts[0].stamp.seq), now());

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

        let fresh = book.missed(&one, Some(GENERATION), Some(0), now());
        let stamp = book.stamp(now(), now());

        assert!(fresh.alerts.is_empty());
        assert!(fresh.cursor >= u64::try_from(now().as_microsecond()).unwrap());
        assert!(stamp.seq > fresh.cursor);
    }

    #[test_case(1, 1 ; "a_cursor_from_before_the_clock_stepped_back")]
    #[test_case(MAX_AFTER_AHEAD * 2, MAX_AFTER_AHEAD ; "a_wild_cursor_only_as_far_as_trusted")]
    fn ledger_an_app_cursor_past_the_clock_moves_it(ahead: u64, moved: u64) {
        let mut book = Book::default();
        let clock = u64::try_from(now().as_microsecond()).unwrap();

        let answered = book.missed(&device(ONE_DEVICE), None, Some(clock + ahead), now());
        let next = book.stamp(now(), now());

        assert_eq!(answered.cursor, clock + moved);
        assert_eq!(next.seq, clock + moved + 1);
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
            book.missed(&one, Some(GENERATION), None, now()).cursor,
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

        let left = book.missed(&one, Some(GENERATION), Some(0), later);

        assert_eq!(left.alerts.len(), kept);
    }

    /// An alert raised long ago may go out after a newer one, as its title
    /// took long to read.
    #[test]
    fn ledger_drops_an_aged_alert_behind_a_newer_one() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let day = SignedDuration::try_from(KEEP_FOR).unwrap();
        let fresh = push_at(&mut book, &one, &session(), Alert::Finished, now());
        push_at(&mut book, &one, &session(), Alert::Finished, now() - day);

        assert_eq!(missed(&mut book, &one, 0), [(fresh, false)]);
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
            Then::LeftTheWait => book.settle(&subject, Wait::Answer),
            Then::LeftABrowserWait => book.settle(&subject, Wait::Browser),
            Then::AskedAgain => push(&mut book, &one, &subject, Alert::Permission, PAYLOADS[1]),
            Then::Finished => push(&mut book, &one, &subject, Alert::Finished, PAYLOADS[1]),
            Then::OtherSessionLeft => book.settle(&session(), Wait::Answer),
        }

        let listed = missed(&mut book, &one, 0);
        assert_eq!(listed[0].1, resolved);
        assert!(listed[1..].iter().all(|(_, resolved)| !resolved));
    }

    /// An ask is logged once its push goes out, which may come after its
    /// session already moved on.
    #[test_case(true ; "wait_ended_before_it_was_logged")]
    #[test_case(false ; "asked_after_the_wait_ended")]
    fn ledger_settles_by_when_an_ask_was_raised(raised_first: bool) {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let subject = session();
        let raised = if raised_first {
            let raised = book.raise(&subject, Alert::Permission, now());
            book.settle(&subject, Wait::Answer);
            raised
        } else {
            book.settle(&subject, Wait::Answer);
            book.raise(&subject, Alert::Permission, now())
        };

        let stamp = book.stamp(raised.at, now());
        let about = About::alert(subject, Alert::Permission, &raised);
        book.record(&one, GENERATION, &stamp, about, PAYLOADS[0].into(), now());

        assert_eq!(missed(&mut book, &one, 0), [(stamp.seq, raised_first)]);
    }

    #[test]
    fn ledger_keeps_no_wait_for_subjects_never_asked_of_and_drops_aged_ones() {
        let mut book = Book::default();
        let day = SignedDuration::try_from(KEEP_FOR).unwrap();
        for _ in 0..PRUNE_FROM {
            book.raise(&session(), Alert::Permission, now() - day);
        }
        book.settle(&session(), Wait::Answer);
        book.raise(&session(), Alert::Finished, now());
        assert_eq!(book.settled.len(), PRUNE_FROM);

        book.raise(&session(), Alert::Permission, now());

        assert_eq!(book.settled.len(), 1);
    }

    #[test]
    fn ledger_digests_are_never_resolved() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        let stamp = book.stamp(now(), now());
        book.record(
            &one,
            GENERATION,
            &stamp,
            About::Digest,
            PAYLOADS[0].into(),
            now(),
        );
        book.settle(&session(), Wait::Answer);

        assert_eq!(missed(&mut book, &one, 0), [(stamp.seq, false)]);
    }

    #[derive(Clone, Copy)]
    enum Forget {
        Unsubscribed,
        Resubscribed,
        Kept,
    }

    #[test_case(Forget::Unsubscribed, 0 ; "push_registration_forgotten_or_signed_out")]
    #[test_case(Forget::Resubscribed, 0 ; "new_subscription")]
    #[test_case(Forget::Kept, 1 ; "still_subscribed")]
    fn ledger_drops_a_log_with_its_subscription(forget: Forget, kept: usize) {
        let mut book = Book::default();
        let (one, other) = (device(ONE_DEVICE), device(OTHER_DEVICE));
        push(&mut book, &one, &session(), Alert::Finished, PAYLOADS[0]);
        push(&mut book, &other, &session(), Alert::Finished, PAYLOADS[0]);

        let subscribed = match forget {
            Forget::Unsubscribed => vec![(other.clone(), registration(GENERATION))],
            Forget::Resubscribed => vec![(one.clone(), registration(NEWER_GENERATION))],
            Forget::Kept => vec![(one.clone(), registration(GENERATION))],
        };
        book.keep(&subscribed);

        assert_eq!(missed(&mut book, &one, 0).len(), kept);
        if matches!(forget, Forget::Unsubscribed) {
            assert_eq!(missed(&mut book, &other, 0).len(), 1);
        }
    }

    #[test_case(None ; "no_subscription")]
    #[test_case(Some(NEWER_GENERATION) ; "another_subscription")]
    fn ledger_answers_nothing_logged_for_an_older_subscription(generation: Option<u64>) {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        push(&mut book, &one, &session(), Alert::Finished, PAYLOADS[0]);

        let answered = book.missed(&one, generation, Some(0), now());

        assert!(answered.alerts.is_empty());
        assert!(missed(&mut book, &one, 0).is_empty());
    }

    #[test]
    fn ledger_record_for_a_new_subscription_starts_over() {
        let mut book = Book::default();
        let one = device(ONE_DEVICE);
        push(&mut book, &one, &session(), Alert::Finished, PAYLOADS[0]);
        let stamp = book.stamp(now(), now());

        book.record(
            &one,
            NEWER_GENERATION,
            &stamp,
            About::Digest,
            Arc::from(PAYLOADS[1]),
            now(),
        );

        let listed = book.missed(&one, Some(NEWER_GENERATION), Some(0), now());
        assert_eq!(listed.alerts.len(), 1);
        assert_eq!(&*listed.alerts[0].payload, PAYLOADS[1]);
    }

    mod reserve {
        use std::fs;

        use jiff::SignedDuration;
        use tempfile::TempDir;

        use super::now;
        use crate::connect::private_state;
        use crate::push::ledger::{KEY_DIRECTORY, Ledger, RESERVE_AHEAD, SEQ_FILE};

        fn stored(dir: &TempDir) -> u64 {
            fs::read_to_string(dir.path().join(KEY_DIRECTORY).join(SEQ_FILE))
                .unwrap()
                .parse()
                .unwrap()
        }

        #[test]
        fn ledger_seq_grows_across_a_restart_after_the_clock_stepped_back() {
            let dir = private_state();
            let before = Ledger::open(dir.path()).unwrap().book().stamp(now(), now());
            let back = now() - SignedDuration::from_hours(2);

            let mut book = Ledger::open(dir.path()).unwrap().0.into_inner().unwrap();
            let cursor = book.cursor(back);
            let after = book.stamp(back, back);

            assert!(cursor > before.seq);
            assert!(after.seq > cursor);
        }

        #[test]
        fn ledger_reserves_ahead_so_not_every_stamp_writes() {
            let dir = private_state();
            let ledger = Ledger::open(dir.path()).unwrap();
            let first = ledger.book().stamp(now(), now());
            let reserved = stored(&dir);

            let later = now() + SignedDuration::from_mins(1);
            let second = ledger.book().stamp(later, later);

            assert_eq!(reserved, first.seq + RESERVE_AHEAD);
            assert!(second.seq < reserved);
            assert_eq!(stored(&dir), reserved);
        }
    }
}
