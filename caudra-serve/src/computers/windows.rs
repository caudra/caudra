//! The windows beside an agent's screenshots: the image's helper lists them with `--windows`
//! while the screenshot is taken, one listing per computer at a time. An answer waits for it
//! only briefly once its frame is ready.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use caudra_agent::tools::native::computer::wire::{DesktopReply, ScreenshotReply};
use caudra_computer::desktop::windows::{
    self, MAX_WINDOWS_BYTES, Read, WINDOWS_FLAG, WINDOWS_TIMEOUT, WindowsError,
};
use caudra_computer::desktop::{AfterShot, DesktopTarget, Desktops, Screenshot, Viewing};
use caudra_computer::registry::Computers;
use caudra_storage::id::ComputerId;
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, WeakShared};
use tokio::time;
use tokio_util::task::AbortOnDropHandle;

use super::desktop::{bounded_run, on_display, screenshot_reply};
use super::observe::{HELPER_EXITED, HELPER_NO_CODE, helper_command};

/// How long an answer waits for the windows once its screenshot is ready.
pub(super) const MAX_CONTEXT_WAIT: Duration = Duration::from_millis(300);
const LISTING_STOPPED: &str = "the listing stopped";
const UNSHOWABLE: &str = "the window list could not be shown";

/// One listing of a computer's windows as it ends.
pub(super) type Listing = Result<Read, WindowsError>;
pub(super) type Flight = AbortOnDropHandle<Listing>;

struct InFlight {
    at: Instant,
    listing: WeakShared<BoxFuture<'static, Listing>>,
}

/// The listings that run, one per computer.
#[derive(Default)]
pub(crate) struct WindowReads {
    flights: Mutex<HashMap<(ComputerId, Option<u64>), InFlight>>,
}

/// The computer whose windows are listed: computer `name`, its desktop `target`, and the
/// computer the call was approved in.
pub(super) struct Listed {
    pub computers: Arc<Computers>,
    pub name: String,
    pub target: DesktopTarget,
    pub expected: Option<ComputerId>,
    pub boot: Option<u64>,
}

impl WindowReads {
    /// The listing of `listed`'s windows that runs now, joined or started. `None` when its image
    /// lists no windows.
    pub(super) fn start(self: &Arc<Self>, listed: Listed) -> Option<Flight> {
        let requested = Instant::now();
        let program = listed
            .target
            .a11y
            .clone()
            .filter(|_| listed.target.windows)?;
        let computer = (listed.target.computer, listed.boot);
        let reads = Arc::clone(self);
        Some(AbortOnDropHandle::new(tokio::spawn(async move {
            reads
                .read(computer, requested, |at| list(listed, program, at))
                .await
        })))
    }

    /// Wait out a read that predates the caller's screen capture, but never use its result.
    async fn read<F>(
        &self,
        computer: (ComputerId, Option<u64>),
        requested: Instant,
        run: impl FnOnce(Instant) -> F,
    ) -> Listing
    where
        F: Future<Output = Listing> + Send + 'static,
    {
        loop {
            let (at, listing) = {
                let mut flights = lock(&self.flights);
                if let Some(flight) = flights.get(&computer)
                    && let Some(listing) = flight.listing.upgrade()
                    && listing.peek().is_none()
                {
                    (flight.at, listing)
                } else {
                    let at = Instant::now();
                    let listing = run(at).boxed().shared();
                    flights.retain(|_, flight| flight.listing.upgrade().is_some());
                    if let Some(weak) = listing.downgrade() {
                        flights.insert(computer, InFlight { at, listing: weak });
                    }
                    break listing;
                }
            };
            if at > requested {
                break listing;
            }
            let _ = listing.await;
        }
        .await
    }
}

/// Lists `listed`'s windows with helper `program`, within [`WINDOWS_TIMEOUT`] and
/// [`MAX_WINDOWS_BYTES`] of output.
async fn list(listed: Listed, program: String, at: Instant) -> Listing {
    let Listed {
        computers,
        name,
        target,
        expected,
        boot,
    } = listed;
    let command = helper_command(program, &[WINDOWS_FLAG]);
    let spec = on_display(&target, command, WINDOWS_TIMEOUT);
    let ran = bounded_run(
        computers,
        &name,
        spec,
        expected,
        boot,
        None,
        MAX_WINDOWS_BYTES,
    )
    .await
    .map_err(|refusal| WindowsError::Helper(refusal.to_string()))?;
    let (stdout, code) = ran.ok_or(WindowsError::TimedOut)?;
    let sample = match code {
        Some(0) => windows::parse(&stdout)?,
        Some(code) => return Err(WindowsError::Helper(format!("{HELPER_EXITED} {code}"))),
        None => return Err(WindowsError::Helper(HELPER_NO_CODE.to_owned())),
    };
    Ok(Read { sample, at })
}

/// The listing an input's screenshot started once the screen after the input was read.
#[derive(Clone, Default)]
pub(super) struct Started(Arc<Mutex<Option<Flight>>>);

impl Started {
    pub(super) fn take(&self) -> Option<Flight> {
        lock(&self.0).take()
    }
}

/// The screenshot an input asks for when `max` is set, which starts listing `listed`'s windows
/// with `reads` as soon as the screen after the input was read, and where that listing goes.
pub(super) fn after_shot(
    reads: &Arc<WindowReads>,
    listed: Listed,
    max: Option<u32>,
) -> (Option<AfterShot>, Started) {
    let started = Started::default();
    let Some(max) = max else {
        return (None, started);
    };
    let settled = listed.target.windows.then(|| {
        let (reads, slot) = (Arc::clone(reads), started.clone());
        Box::new(move || *lock(&slot.0) = reads.start(listed)) as Box<dyn FnOnce() + Send>
    });
    (Some(AfterShot { max, settled }), started)
}

/// What `flight` listed, waiting at most [`MAX_CONTEXT_WAIT`] more for it. `None` without a
/// flight.
pub(super) async fn landed(flight: Option<Flight>) -> Option<Listing> {
    let flight = flight?;
    Some(match time::timeout(MAX_CONTEXT_WAIT, flight).await {
        Ok(Ok(listing)) => listing,
        Ok(Err(_)) => Err(WindowsError::Helper(LISTING_STOPPED.to_owned())),
        Err(_) => Err(WindowsError::TimedOut),
    })
}

/// Screenshot `shot` of `target` as the agent receives it, with the windows `listing` read
/// beside it as `viewing` shows them, or why they are missing.
pub(super) fn shot_reply(
    desktops: &Desktops,
    target: &DesktopTarget,
    shot: Screenshot,
    listing: Option<Listing>,
    viewing: Viewing<'_>,
) -> ScreenshotReply {
    let shown = listing.map(|listing| {
        let context = desktops.context(target, &shot, &listing?, viewing)?;
        serde_json::to_value(context)
            .and_then(serde_json::from_value::<DesktopReply>)
            .map_err(|_| WindowsError::Malformed(UNSHOWABLE.to_owned()))
    });
    let (desktop, windows_error) = match shown {
        Some(Ok(desktop)) => (Some(desktop), None),
        Some(Err(error)) => (None, Some(error.to_string())),
        None => (None, None),
    };
    ScreenshotReply {
        desktop,
        windows_error,
        ..screenshot_reply(shot)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use std::pin::pin;
    use std::time::{Duration, Instant};

    use caudra_computer::desktop::windows::WindowsError;
    use caudra_storage::id::ComputerId;
    use futures_util::poll;
    use tokio::sync::oneshot;

    use super::{WindowReads, lock};

    const SECOND_RESULT: WindowsError = WindowsError::Version(1);

    #[tokio::test]
    async fn a_post_input_capture_waits_for_a_new_listing() {
        let reads = WindowReads::default();
        let computer = (ComputerId::generate(), None);
        let (finish, wait) = oneshot::channel();
        let mut first = pin!(reads.read(computer, Instant::now(), |_| async move {
            wait.await.expect("listing released");
            Err(WindowsError::TimedOut)
        }));
        assert!(poll!(&mut first).is_pending());
        let started = lock(&reads.flights)[&computer].at;
        let earlier = started - Duration::from_nanos(1);
        let mut joined = pin!(reads.read(computer, earlier, |_| async { Err(SECOND_RESULT) }));
        let settled = started + Duration::from_nanos(1);
        let mut after = pin!(reads.read(computer, settled, |_| async { Err(SECOND_RESULT) }));
        assert!(poll!(&mut joined).is_pending());
        assert!(poll!(&mut after).is_pending());
        finish.send(()).expect("first listing still running");
        assert_eq!(first.await.unwrap_err(), WindowsError::TimedOut);
        assert_eq!(after.await.unwrap_err(), SECOND_RESULT);
        assert_eq!(joined.await.unwrap_err(), WindowsError::TimedOut);
    }
}
