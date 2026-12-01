//! The process's writer for the shared message history. One thread owns the
//! connection, so peer state never waits on the database and every report
//! reaches it in the order it was made.

#[cfg(debug_assertions)]
use std::convert::Infallible;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use caudra_config::MessagingConfig;
use caudra_providers::PeerAudience;
use caudra_storage::StateDir;
use caudra_storage::messages::{
    MessageLog, MessageLogError, MessageRecipient, NewMessage, Retention, WorkRefusal,
};
use flume::{Receiver, Sender};

use super::wall_ms;

const PRUNE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const WRITER_THREAD: &str = "caudra-message-history";
const UNAVAILABLE: &str = "Message history is unavailable";
pub(super) const STOPPED: &str = "The message history writer stopped";

type Job = Box<dyn FnOnce(&mut MessageLog) + Send>;

/// How long the shared history keeps messages, whichever process prunes it.
pub fn history_retention(messaging: &MessagingConfig) -> Retention {
    Retention {
        days: messaging.history_days,
        max_messages: messaging.history_max_messages,
    }
}

/// Queues work for the writer thread. Cheap to clone; every clone feeds the
/// same thread.
#[derive(Clone)]
pub(super) struct MessageHistory {
    jobs: Sender<Job>,
}

/// Waits for queued reports when dropped, so they outlive the process's last
/// session. Must be dropped after every [`MessageHistory`] clone.
pub(super) struct HistoryWriter(Option<JoinHandle<()>>);

impl Drop for HistoryWriter {
    fn drop(&mut self) {
        if let Some(thread) = self.0.take()
            && thread.join().is_err()
        {
            tracing::warn!("message history writer panicked");
        }
    }
}

impl MessageHistory {
    /// A history whose writer is gone, so every query fails: a host without
    /// messaging records nothing.
    #[cfg(debug_assertions)]
    pub(super) fn stopped() -> (Self, HistoryWriter) {
        let (jobs, _) = flume::unbounded();
        (Self { jobs }, HistoryWriter(None))
    }

    pub(super) fn open(
        state_dir: &StateDir,
        messaging: &MessagingConfig,
    ) -> Result<(Self, HistoryWriter), String> {
        let retention = history_retention(messaging);
        let log = MessageLog::open(state_dir, &retention, wall_ms())
            .map_err(|error| format!("{UNAVAILABLE}: {error}"))?;
        let (jobs, queue) = flume::unbounded();
        let thread = thread::Builder::new()
            .name(WRITER_THREAD.into())
            .spawn(move || write(log, &queue, &retention))
            .map_err(|error| format!("{UNAVAILABLE}: {error}"))?;
        Ok((Self { jobs }, HistoryWriter(Some(thread))))
    }

    /// Runs `job` after everything queued before it and returns its result.
    /// A refused change reads as the refusal alone.
    pub(super) async fn query<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut MessageLog) -> Result<T, MessageLogError> + Send + 'static,
    ) -> Result<T, String> {
        self.queued(job).await
    }

    /// [`Self::query`], queued at once rather than when first awaited, so it
    /// keeps its place ahead of whatever the caller queues next.
    fn queued<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut MessageLog) -> Result<T, MessageLogError> + Send + 'static,
    ) -> impl Future<Output = Result<T, String>> + Send + 'static {
        let (reply, result) = flume::bounded(1);
        let sent = self
            .jobs
            .send(Box::new(move |log| {
                let _ = reply.send(job(log).map_err(|error| match error {
                    MessageLogError::Refused(refusal) => refusal.to_string(),
                    error => format!("{UNAVAILABLE}: {error}"),
                }));
            }))
            .map_err(|_| STOPPED.to_owned());
        async move {
            sent?;
            result.recv_async().await.map_err(|_| STOPPED.to_owned())?
        }
    }

    /// [`Self::query`], keeping a refused change apart from a history that
    /// could not answer.
    pub(super) async fn decide<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut MessageLog) -> Result<T, MessageLogError> + Send + 'static,
    ) -> Result<Result<T, WorkRefusal>, String> {
        self.decided(job).await
    }

    /// [`Self::decide`], queued at once as [`Self::queued`] is.
    pub(super) fn decided<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut MessageLog) -> Result<T, MessageLogError> + Send + 'static,
    ) -> impl Future<Output = Result<Result<T, WorkRefusal>, String>> + Send + 'static {
        self.queued(move |log| match job(log) {
            Ok(value) => Ok(Ok(value)),
            Err(MessageLogError::Refused(refusal)) => Ok(Err(refusal)),
            Err(error) => Err(error),
        })
    }

    /// Holds the writer at the job queued now until the returned sender
    /// drops, so what is queued meanwhile waits.
    #[cfg(debug_assertions)]
    pub(super) fn hold(&self) -> Sender<Infallible> {
        let (entered, on_entered) = flume::bounded(1);
        let (release, held) = flume::bounded(0);
        self.report(move |_| {
            let _ = entered.send(());
            let _ = held.recv();
            Ok(())
        });
        let _ = on_entered.recv();
        release
    }

    /// Queues `job` without waiting for it. Reports describe what already
    /// happened, so a failure is logged rather than undoing anything.
    pub(super) fn report(
        &self,
        job: impl FnOnce(&mut MessageLog) -> Result<(), MessageLogError> + Send + 'static,
    ) {
        let job: Job = Box::new(move |log| {
            if let Err(error) = job(log) {
                tracing::warn!(%error, "message history update failed");
            }
        });
        if self.jobs.send(job).is_err() {
            tracing::warn!(STOPPED);
        }
    }

    pub(super) async fn record(
        &self,
        message: NewMessage,
        recipients: Vec<MessageRecipient>,
    ) -> Result<i64, String> {
        self.query(move |log| log.record(&message, &recipients))
            .await
    }

    /// How many consumer groups a publication on `audience` would queue
    /// work for.
    pub(super) async fn group_destinations(
        &self,
        audience: &PeerAudience,
    ) -> Result<usize, String> {
        let Some(topic) = audience.topic().map(str::to_owned) else {
            return Ok(0);
        };
        self.query(move |log| Ok(log.groups_matching(&topic)?.len()))
            .await
    }

    pub(super) fn receipt(
        &self,
        sender_route: String,
        message_id: String,
        recipient_session: String,
        status: String,
        reason: Option<String>,
    ) {
        self.report(move |log| {
            log.record_receipt(
                &sender_route,
                &message_id,
                &recipient_session,
                &status,
                reason.as_deref(),
                wall_ms(),
            )
        });
    }
}

fn write(mut log: MessageLog, queue: &Receiver<Job>, retention: &Retention) {
    let mut pruned: Option<Instant> = None;
    for job in queue.iter() {
        job(&mut log);
        if pruned.is_none_or(|pruned| pruned.elapsed() >= PRUNE_INTERVAL) {
            pruned = Some(Instant::now());
            prune(&mut log, retention, wall_ms());
        }
    }
}

/// Drops the messages past `retention`, the finished commissions past
/// theirs, and the expired retry keys, as of `now_ms`.
fn prune(log: &mut MessageLog, retention: &Retention, now_ms: u64) {
    if let Err(error) = log.prune(retention, now_ms) {
        tracing::warn!(%error, "message history pruning failed");
    }
    match log.commissions().prune(now_ms) {
        Ok(0) => {}
        Ok(pruned) => tracing::debug!(pruned, "pruned finished commissions"),
        Err(error) => tracing::warn!(%error, "commission pruning failed"),
    }
    match log.requests().prune(now_ms) {
        Ok(0) => {}
        Ok(pruned) => tracing::debug!(pruned, "pruned expired retry keys"),
        Err(error) => tracing::warn!(%error, "retry key pruning failed"),
    }
}
