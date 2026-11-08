//! Letting go of a session another process of this user takes over: what a
//! terminal is asked, what it does next with the session, and how the
//! process taking over asks.

#[cfg(unix)]
use std::time::UNIX_EPOCH;
use std::time::{Duration, SystemTime};

use caudra_storage::id::CaudraId;
use serde::{Deserialize, Serialize};

/// Whether a terminal can be asked to let go of a session here: only where
/// its lease names the process holding it and that process can be told
/// from the socket it answers on.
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
#[cfg(unix)]
pub(super) const TERMINAL_GONE: &str = "The terminal closed before it let go of the session";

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
pub(super) type ReleaseAnswer = Result<Option<i64>, String>;

/// Another process of this user asks this one to let go of `session`, and
/// waits for the answer until `deadline`.
pub struct ReleaseRequest {
    session: CaudraId,
    when: ReleaseWhen,
    deadline: SystemTime,
    cancelled: bool,
    reply: flume::Sender<ReleaseAnswer>,
}

impl ReleaseRequest {
    #[cfg(unix)]
    pub(super) fn new(
        session: CaudraId,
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

    /// A request as a terminal hears it, asked by no process: the answer
    /// comes on the receiver, and dropping it abandons the request.
    #[cfg(all(any(test, feature = "test-support"), unix))]
    pub fn asked(
        session: CaudraId,
        when: ReleaseWhen,
        deadline: SystemTime,
    ) -> (Self, flume::Receiver<Result<Option<i64>, String>>) {
        Self::new(session, when, deadline)
    }

    pub fn session(&self) -> CaudraId {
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

#[cfg(unix)]
pub(super) fn deadline_at(deadline_ms: u64) -> SystemTime {
    let asked = UNIX_EPOCH + Duration::from_millis(deadline_ms);
    asked.min(SystemTime::now() + RELEASE_LIMIT)
}

#[cfg(unix)]
pub(super) fn deadline_ms(within: Duration) -> u64 {
    (SystemTime::now() + within)
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// What became of a release once the terminal's answer came, or none did.
#[cfg(unix)]
pub(super) fn answered(answer: Option<Result<ReleaseAnswer, flume::RecvError>>) -> ReleaseAnswer {
    match answer {
        Some(Ok(answer)) => answer,
        Some(Err(flume::RecvError::Disconnected)) => Err(TERMINAL_GONE.into()),
        None => Err(RELEASE_TIMED_OUT.into()),
    }
}

/// Asks the terminal process `holder`, which holds `session`'s lease, to
/// let go of it as `when` says, waiting up to `within` (at most
/// [`RELEASE_LIMIT`]) for its answer: the write version of its last save.
/// Only that process is asked, so no other terminal listing the session
/// acts on it.
pub async fn release_session(
    session: CaudraId,
    holder: u32,
    when: ReleaseWhen,
    within: Duration,
) -> Result<Option<i64>, ReleaseFailure> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let directory = super::unix::runtime_directory()
            .and_then(super::unix::Directory::open)
            .map_err(ReleaseFailure::Unavailable)?;
        super::unix::release(&directory, session, holder, when, within).await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (session, holder, when, within);
        Err(ReleaseFailure::Unsupported)
    }
}

/// [`release_session`] for the hosts started in `directory`.
#[cfg(all(any(test, feature = "test-support"), unix))]
pub async fn release_session_in(
    directory: std::path::PathBuf,
    session: CaudraId,
    holder: u32,
    when: ReleaseWhen,
    within: Duration,
) -> Result<Option<i64>, ReleaseFailure> {
    let directory = super::unix::Directory::open(directory).map_err(ReleaseFailure::Unavailable)?;
    super::unix::release(&directory, session, holder, when, within).await
}

#[cfg(all(test, unix))]
mod tests {
    use std::process;

    use async_io::Timer;
    use caudra_terminal_host::status::PaneState;
    use futures_lite::future::{self, poll_once};
    use test_case::test_case;

    use super::super::tests::directory;
    use super::super::{PeerHost, PeerPresence, PeerStatus};
    use super::*;

    const TITLE: &str = "Fix the flaky build";
    const SAVED_AT: i64 = 7;
    const WAIT: Duration = Duration::from_secs(5);
    const SHORT_WAIT: Duration = Duration::from_millis(200);
    const NO_REQUEST: &str = "a take-over reached a terminal that must not hear it";
    const NOT_HEARD: &str = "the terminal never heard the take-over";
    const ANSWERED_EARLY: &str = "the take-over was answered before the terminal let go";
    const STILL_WAITING: &str = "the terminal still waits on an asker that gave up";

    /// A host in a fresh directory listing one idle session.
    fn listed() -> (tempfile::TempDir, PeerHost, PeerPresence) {
        let directory = directory();
        let host = PeerHost::listed_in(directory.path().to_owned()).unwrap();
        let mut presence = host.show(CaudraId::generate()).unwrap();
        presence.report(
            TITLE,
            directory.path(),
            PeerStatus::new(PaneState::Idle, Vec::new()),
        );
        (directory, host, presence)
    }

    /// A terminal: a host that hears take-overs, listing one idle session.
    fn terminal() -> (
        tempfile::TempDir,
        flume::Receiver<ReleaseRequest>,
        PeerPresence,
    ) {
        let (directory, host, presence) = listed();
        (directory, host.take_releases(), presence)
    }

    fn ask(
        directory: &tempfile::TempDir,
        session: CaudraId,
        holder: u32,
        when: ReleaseWhen,
        within: Duration,
    ) -> smol::Task<Result<Option<i64>, ReleaseFailure>> {
        smol::spawn(release_session_in(
            directory.path().to_owned(),
            session,
            holder,
            when,
            within,
        ))
    }

    /// The next take-over the terminal hears, which must come within [`WAIT`].
    async fn heard(releases: &flume::Receiver<ReleaseRequest>) -> ReleaseRequest {
        future::or(async { releases.recv_async().await.ok() }, async {
            Timer::after(WAIT).await;
            None
        })
        .await
        .expect(NOT_HEARD)
    }

    #[test]
    fn release_waits_for_idle() {
        smol::block_on(async {
            let (directory, releases, presence) = terminal();
            let mut asked = ask(
                &directory,
                presence.session_id(),
                process::id(),
                ReleaseWhen::Idle,
                WAIT,
            );

            let mut request = heard(&releases).await;

            assert_eq!(request.session(), presence.session_id());
            assert_eq!(request.when(), ReleaseWhen::Idle);
            for _ in 0..3 {
                assert_eq!(request.step(false), ReleaseStep::Wait);
            }
            assert!(poll_once(&mut asked).await.is_none(), "{ANSWERED_EARLY}");
            assert_eq!(request.step(true), ReleaseStep::Close);
            request.released(Some(SAVED_AT));
            assert_eq!(asked.await, Ok(Some(SAVED_AT)));
        });
    }

    #[test]
    fn release_now_cancels() {
        smol::block_on(async {
            let (directory, releases, presence) = terminal();
            let asked = ask(
                &directory,
                presence.session_id(),
                process::id(),
                ReleaseWhen::Now,
                WAIT,
            );

            let mut request = heard(&releases).await;

            assert_eq!(request.step(false), ReleaseStep::Cancel);
            assert_eq!(request.step(false), ReleaseStep::Wait);
            assert_eq!(request.step(true), ReleaseStep::Close);
            request.released(None);
            assert_eq!(asked.await, Ok(None));
        });
    }

    #[test]
    fn release_now_of_an_idle_session_closes_it_at_once() {
        let (mut request, _answer) =
            ReleaseRequest::new(CaudraId::generate(), ReleaseWhen::Now, SystemTime::now());

        assert_eq!(request.step(true), ReleaseStep::Close);
    }

    #[test]
    fn release_of_unknown_session_errors() {
        smol::block_on(async {
            let (directory, releases, _presence) = terminal();

            let answered = ask(
                &directory,
                CaudraId::generate(),
                process::id(),
                ReleaseWhen::Now,
                WAIT,
            )
            .await;

            assert_eq!(
                answered,
                Err(ReleaseFailure::Refused(UNKNOWN_SESSION.into()))
            );
            assert!(releases.is_empty(), "{NO_REQUEST}");
        });
    }

    /// A take-over asks only the process that holds the session, so a
    /// terminal that lists it but is not that process never hears it.
    #[test]
    fn release_asks_only_the_holder() {
        smol::block_on(async {
            let (directory, releases, presence) = terminal();

            let answered = ask(
                &directory,
                presence.session_id(),
                process::id().wrapping_add(1),
                ReleaseWhen::Now,
                WAIT,
            )
            .await;

            assert_eq!(answered, Err(ReleaseFailure::NotListed));
            assert!(releases.is_empty(), "{NO_REQUEST}");
        });
    }

    /// An asker that stops waiting leaves the request it sent abandoned, so
    /// the terminal keeps the session.
    #[test_case(ReleaseWhen::Idle ; "idle")]
    #[test_case(ReleaseWhen::Now ; "now")]
    fn release_whose_asker_gave_up_is_abandoned(when: ReleaseWhen) {
        smol::block_on(async {
            let (directory, releases, presence) = terminal();
            let asked = ask(
                &directory,
                presence.session_id(),
                process::id(),
                when,
                RELEASE_LIMIT,
            );
            let request = heard(&releases).await;
            assert!(!request.abandoned());

            drop(asked);

            let gave_up = future::or(
                async {
                    while !request.abandoned() {
                        future::yield_now().await;
                    }
                    true
                },
                async {
                    Timer::after(WAIT).await;
                    false
                },
            )
            .await;
            assert!(gave_up, "{STILL_WAITING}");
        });
    }

    /// A process that never said it lets go of sessions, such as one
    /// running without a terminal, is not asked.
    #[test]
    fn release_of_a_host_that_takes_none_is_not_listed() {
        smol::block_on(async {
            let (directory, _host, presence) = listed();

            let answered = ask(
                &directory,
                presence.session_id(),
                process::id(),
                ReleaseWhen::Now,
                WAIT,
            )
            .await;

            assert_eq!(answered, Err(ReleaseFailure::NotListed));
        });
    }

    /// A terminal that goes away while asked, as one quitting does, is
    /// gone rather than refusing: its exit lets go of the session.
    #[test]
    fn release_dropped_by_a_terminal_going_away_is_gone() {
        smol::block_on(async {
            let (directory, releases, presence) = terminal();
            let asked = ask(
                &directory,
                presence.session_id(),
                process::id(),
                ReleaseWhen::Now,
                WAIT,
            );

            drop(heard(&releases).await);

            assert_eq!(asked.await, Err(ReleaseFailure::Gone(TERMINAL_GONE.into())));
        });
    }

    #[test]
    fn release_past_its_deadline_is_abandoned() {
        let (request, _answer) = ReleaseRequest::new(
            CaudraId::generate(),
            ReleaseWhen::Idle,
            SystemTime::now() - SHORT_WAIT,
        );

        assert!(request.abandoned());
    }

    #[test]
    fn release_whose_asker_hung_up_is_abandoned() {
        let (request, answer) = ReleaseRequest::new(
            CaudraId::generate(),
            ReleaseWhen::Idle,
            SystemTime::now() + WAIT,
        );
        drop(answer);

        assert!(request.abandoned());
    }

    #[test]
    fn a_deadline_past_the_limit_is_cut_to_it() {
        let asked = deadline_ms(RELEASE_LIMIT.saturating_mul(6));

        assert!(deadline_at(asked) <= SystemTime::now() + RELEASE_LIMIT);
    }
}
