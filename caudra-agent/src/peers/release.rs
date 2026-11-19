//! Letting go of a session another process of this user takes over: what a
//! terminal is asked, what it does next with the session, and how the
//! process taking over asks.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use caudra_storage::id::SessionId;
use serde::{Deserialize, Serialize};

/// Whether a terminal can be asked to let go of a session here: only where
/// its lease names the process holding it.
pub const RELEASE_SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "macos"));
/// The longest a take-over waits for a terminal to let go of a session.
pub const RELEASE_LIMIT: Duration = Duration::from_secs(10);
pub const RELEASE_UNSAVED_EDITS: &str =
    "This terminal has unsaved edits in its workbench. Save or discard them there first";
pub const UNKNOWN_SESSION: &str = "This terminal does not have that session open";
pub const RELEASE_EXPIRED: &str = "The take-over gave up before this terminal heard it";
pub const TOO_MANY_RELEASES: &str = "This terminal has too many take-overs waiting";
pub const NOT_LISTED: &str = "The program holding this session does not take take-over requests";
pub const RELEASE_TIMED_OUT: &str = "The terminal did not let go of the session in time";
pub const RELEASE_UNSUPPORTED: &str = "Taking over a session is not supported on this platform";
pub const RELEASE_BUSY: &str = "The terminal is busy with work it must finish first";
pub const RELEASE_REOPENED: &str =
    "The terminal opened the session again after the take-over started. Try again";
pub const TERMINAL_GONE: &str = "The terminal closed before it let go of the session";

/// When a terminal lets go of a session it is asked to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseWhen {
    /// Once the running turn, and whatever it waits on, ends.
    #[default]
    Idle,
    /// At once, cancelling the running turn.
    Now,
}

/// What a terminal does next with a session it was asked to let go of.
#[derive(Debug, PartialEq, Eq)]
pub enum ReleaseStep {
    Wait,
    /// Cancel the running turn, then wait for it to stop.
    Cancel,
    /// Save and close the session, then answer.
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReleaseFailure {
    #[error("{NOT_LISTED}")]
    NotListed,
    #[error("{RELEASE_TIMED_OUT}")]
    TimedOut,
    #[error("{RELEASE_UNSUPPORTED}")]
    Unsupported,
    #[error("{RELEASE_UNSAVED_EDITS}")]
    UnsavedEdits,
    /// The terminal answered that it would not let go, and why.
    #[error("{0}")]
    Refused(String),
    /// The terminal went away while asked, which lets go of its lease.
    #[error("{0}")]
    Gone(String),
    #[error("{0}")]
    Unavailable(String),
}

/// The write version of the session's last save, or why it stays open.
pub type ReleaseAnswer = Result<Option<i64>, String>;

/// Another process of this user asks this one to let go of `session`, and
/// waits for the answer until `deadline`.
pub struct ReleaseRequest {
    session: SessionId,
    when: ReleaseWhen,
    deadline: SystemTime,
    cancelled: bool,
    reply: flume::Sender<ReleaseAnswer>,
}

impl ReleaseRequest {
    /// A request as a terminal hears it: the answer comes on the receiver,
    /// and dropping it abandons the request.
    pub fn new(
        session: SessionId,
        when: ReleaseWhen,
        deadline: SystemTime,
    ) -> (Self, flume::Receiver<ReleaseAnswer>) {
        let (reply, answer) = flume::bounded(1);
        let request = Self {
            session,
            when,
            deadline,
            cancelled: false,
            reply,
        };
        (request, answer)
    }

    pub fn session(&self) -> SessionId {
        self.session
    }

    pub fn when(&self) -> ReleaseWhen {
        self.when
    }

    /// Whether the asker stopped waiting, so the session stays here.
    pub fn abandoned(&self) -> bool {
        self.abandoned_at(SystemTime::now())
    }

    /// Whether the asker stopped waiting by `now`: it hung up, or `now` is
    /// past the deadline it asked by, which bounds everything the terminal
    /// does to let go, its last save included.
    pub fn abandoned_at(&self, now: SystemTime) -> bool {
        self.reply.is_disconnected() || now >= self.deadline
    }

    /// What to do with the session, `idle` saying whether it runs nothing
    /// now. A turn is cancelled at most once.
    pub fn step(&mut self, idle: bool) -> ReleaseStep {
        if idle {
            return ReleaseStep::Close;
        }
        if self.when == ReleaseWhen::Now && !self.cancelled {
            self.cancelled = true;
            return ReleaseStep::Cancel;
        }
        ReleaseStep::Wait
    }

    /// Says the session is closed here, its last save at `write_version`.
    pub fn released(self, write_version: Option<i64>) {
        let _ = self.reply.send(Ok(write_version));
    }

    pub fn refuse(self, reason: String) {
        let _ = self.reply.send(Err(reason));
    }
}

/// When a release asked to end by `deadline_ms`, Unix time in milliseconds,
/// gives up: never later than [`RELEASE_LIMIT`] from now.
pub fn deadline_at(deadline_ms: u64) -> SystemTime {
    let asked = UNIX_EPOCH + Duration::from_millis(deadline_ms);
    asked.min(SystemTime::now() + RELEASE_LIMIT)
}

#[cfg(test)]
mod tests {
    use caudra_terminal_host::status::PaneState;
    use test_case::test_case;

    use super::super::{PeerHost, PeerPresence, PeerStatus};
    use super::*;

    const SAVED_AT: i64 = 7;
    const WAIT: Duration = Duration::from_secs(5);
    const SHORT_WAIT: Duration = Duration::from_millis(200);
    const NO_REQUEST: &str = "a take-over reached a terminal that must not hear it";
    const NOT_HEARD: &str = "the terminal never heard the take-over";
    const ANSWERED_EARLY: &str = "the take-over was answered before the terminal let go";

    /// A host listing one idle session.
    fn listed() -> (PeerHost, PeerPresence) {
        let host = PeerHost::listed().unwrap();
        let mut presence = host.show(SessionId::generate()).unwrap();
        presence.report(PeerStatus::new(PaneState::Idle, Vec::new(), Vec::new()));
        (host, presence)
    }

    /// A terminal: a host that hears take-overs, listing one idle session.
    fn terminal() -> (PeerHost, flume::Receiver<ReleaseRequest>, PeerPresence) {
        let (host, presence) = listed();
        let releases = host.take_releases();
        (host, releases, presence)
    }

    fn ask(
        host: &PeerHost,
        session: SessionId,
        when: ReleaseWhen,
    ) -> Result<flume::Receiver<ReleaseAnswer>, &'static str> {
        let (request, answer) = ReleaseRequest::new(session, when, SystemTime::now() + WAIT);
        host.hand_release(request).map(|()| answer)
    }

    #[test]
    fn release_waits_for_idle() {
        let (host, releases, presence) = terminal();
        let answer = ask(&host, presence.session_id(), ReleaseWhen::Idle).unwrap();

        let mut request = releases.try_recv().expect(NOT_HEARD);

        assert_eq!(request.session(), presence.session_id());
        assert_eq!(request.when(), ReleaseWhen::Idle);
        for _ in 0..3 {
            assert_eq!(request.step(false), ReleaseStep::Wait);
        }
        assert!(answer.is_empty(), "{ANSWERED_EARLY}");
        assert_eq!(request.step(true), ReleaseStep::Close);
        request.released(Some(SAVED_AT));
        assert_eq!(answer.try_recv(), Ok(Ok(Some(SAVED_AT))));
    }

    #[test]
    fn release_now_cancels() {
        let (host, releases, presence) = terminal();
        let answer = ask(&host, presence.session_id(), ReleaseWhen::Now).unwrap();

        let mut request = releases.try_recv().expect(NOT_HEARD);

        assert_eq!(request.step(false), ReleaseStep::Cancel);
        assert_eq!(request.step(false), ReleaseStep::Wait);
        assert_eq!(request.step(true), ReleaseStep::Close);
        request.released(None);
        assert_eq!(answer.try_recv(), Ok(Ok(None)));
    }

    #[test]
    fn release_now_of_an_idle_session_closes_it_at_once() {
        let (mut request, _answer) =
            ReleaseRequest::new(SessionId::generate(), ReleaseWhen::Now, SystemTime::now());

        assert_eq!(request.step(true), ReleaseStep::Close);
    }

    #[test]
    fn release_of_unknown_session_errors() {
        let (host, releases, _presence) = terminal();

        let answered = ask(&host, SessionId::generate(), ReleaseWhen::Now);

        assert_eq!(answered.err(), Some(UNKNOWN_SESSION));
        assert!(releases.is_empty(), "{NO_REQUEST}");
    }

    /// An asker that stops waiting leaves the request it sent abandoned, so
    /// the terminal keeps the session.
    #[test_case(ReleaseWhen::Idle ; "idle")]
    #[test_case(ReleaseWhen::Now ; "now")]
    fn release_whose_asker_gave_up_is_abandoned(when: ReleaseWhen) {
        let (host, releases, presence) = terminal();
        let answer = ask(&host, presence.session_id(), when).unwrap();
        let request = releases.try_recv().expect(NOT_HEARD);
        assert!(!request.abandoned());

        drop(answer);

        assert!(request.abandoned());
    }

    /// A process that never said it lets go of sessions, such as one
    /// running without a terminal, is not asked.
    #[test]
    fn release_of_a_host_that_takes_none_is_not_listed() {
        let (host, presence) = listed();

        let answered = ask(&host, presence.session_id(), ReleaseWhen::Now);

        assert_eq!(answered.err(), Some(NOT_LISTED));
    }

    #[test]
    fn release_past_its_deadline_is_abandoned() {
        let (request, _answer) = ReleaseRequest::new(
            SessionId::generate(),
            ReleaseWhen::Idle,
            SystemTime::now() - SHORT_WAIT,
        );

        assert!(request.abandoned());
    }

    #[test]
    fn a_deadline_past_the_limit_is_cut_to_it() {
        let asked = SystemTime::now() + RELEASE_LIMIT.saturating_mul(6);
        let asked_ms = asked.duration_since(UNIX_EPOCH).unwrap().as_millis() as u64;

        assert!(deadline_at(asked_ms) <= SystemTime::now() + RELEASE_LIMIT);
    }
}
