//! Hub-side transport. The caller resolves the two nodes with the computer service scope.

#[cfg(test)]
use std::collections::BTreeSet;
#[cfg(test)]
use std::future::ready;
use std::mem;
#[cfg(test)]
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::response::Response;
use caudra_computer::registry::transfer::{ImportTicket, Part, sha256_hex};
use caudra_storage::id::ComputerId;
use futures_util::{StreamExt, TryStreamExt};
use http::header::{CONTENT_LENGTH, CONTENT_RANGE, RANGE};
use http::{Request, StatusCode};
use sha2::{Digest, Sha256};
use thiserror::Error;
#[cfg(test)]
use tokio::sync::Notify;
use tokio::sync::oneshot;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

use super::transfer::{EXPORTS, IMPORTS};
use crate::node::{Caller, Node};

const STATUS_LIMIT: usize = 4096;
const ATTEMPTS: u32 = 8;
#[cfg(not(test))]
const FIRST_RETRY: Duration = Duration::from_millis(500);
#[cfg(test)]
const FIRST_RETRY: Duration = Duration::ZERO;
const MAX_RETRY: Duration = Duration::from_secs(30);

pub(crate) struct Relay<'a> {
    pub source: &'a dyn Node,
    pub export: ComputerId,
    pub target: &'a dyn Node,
    pub import: ComputerId,
    pub caller: &'a Caller,
    #[cfg(test)]
    pub pause_send: Option<Arc<Notify>>,
    #[cfg(test)]
    pub truncate: Option<Arc<Truncate>>,
}

#[derive(Debug, Error)]
pub(crate) enum RelayError {
    #[error("transfer cancelled")]
    Cancelled,
    #[error("the source could not send the requested range ({0})")]
    Source(StatusCode),
    #[error("the target could not resume the transfer ({0})")]
    Target(StatusCode),
    #[error("the transfer ended before the target confirmed the expected bytes")]
    Incomplete,
    #[error("the source file changed during the transfer")]
    Changed,
    #[error("invalid transfer request: {0}")]
    Request(#[from] http::Error),
}

impl RelayError {
    fn resumable(&self) -> bool {
        match self {
            Self::Incomplete => true,
            Self::Source(status) | Self::Target(status) => {
                status.is_server_error() || *status == StatusCode::REQUEST_TIMEOUT
            }
            Self::Cancelled | Self::Changed | Self::Request(_) => false,
        }
    }
}

/// Test hook: cut the first attempt of each part short and record every attempt's offset.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Truncate {
    cut: Mutex<BTreeSet<String>>,
    pub offsets: Mutex<Vec<u64>>,
}

impl Relay<'_> {
    async fn received(&self, reply: Response, part: &Part) -> Result<u64, RelayError> {
        if !reply.status().is_success() {
            return Err(RelayError::Target(reply.status()));
        }
        let bytes = to_bytes(reply.into_body(), STATUS_LIMIT)
            .await
            .map_err(|_| RelayError::Incomplete)?;
        let ticket: ImportTicket =
            serde_json::from_slice(&bytes).map_err(|_| RelayError::Incomplete)?;
        ticket
            .received
            .get(&part.name)
            .copied()
            .filter(|n| ticket.import == self.import && *n <= part.size)
            .ok_or(RelayError::Incomplete)
    }

    /// Progress is cumulative bytes in this part and bytes/sec on this attempt. Only the
    /// destination can verify a resumed part's entire digest, including its earlier prefix.
    /// A lost link or a node error resumes from the bytes the target already holds.
    pub(crate) async fn copy_part(
        &self,
        part: &Part,
        cancel: &CancellationToken,
        progress: impl FnMut(u64, u64) + Clone + Send + 'static,
    ) -> Result<(), RelayError> {
        let mut delay = FIRST_RETRY;
        for attempt in 1..=ATTEMPTS {
            let result = tokio::select! {
                biased;
                () = cancel.cancelled() => Err(RelayError::Cancelled),
                result = self.stream(part, cancel.clone(), progress.clone()) => result,
            };
            match result {
                Err(error) if attempt < ATTEMPTS && error.resumable() => {
                    tracing::info!(%error, attempt, part = %part.name, "resuming transfer part");
                    tokio::select! {
                        biased;
                        () = cancel.cancelled() => return Err(RelayError::Cancelled),
                        () = sleep(delay) => (),
                    }
                    delay = (delay * 2).min(MAX_RETRY);
                }
                result => return result,
            }
        }
        Err(RelayError::Incomplete)
    }

    async fn stream(
        &self,
        part: &Part,
        cancel: CancellationToken,
        mut progress: impl FnMut(u64, u64) + Send + 'static,
    ) -> Result<(), RelayError> {
        if !part.known_name() || part.size == 0 {
            return Err(RelayError::Incomplete);
        }
        let import = format!("{IMPORTS}/{}", self.import);
        let status = Request::get(&import)
            .extension(self.caller.clone())
            .body(Body::empty())?;
        let offset = self.received(self.target.http(status).await, part).await?;
        if offset == part.size {
            return Ok(());
        }
        let request = Request::get(format!("{EXPORTS}/{}/parts/{}", self.export, part.name))
            .extension(self.caller.clone())
            .header(RANGE, format!("bytes={offset}-"))
            .body(Body::empty())?;
        let reply = self.source.http(request).await;
        let size = part.size;
        let range = format!("bytes {offset}-{}/{size}", size - 1);
        if reply.status() != StatusCode::PARTIAL_CONTENT
            || !reply
                .headers()
                .get(CONTENT_RANGE)
                .is_some_and(|value| value == &range)
        {
            return Err(RelayError::Source(reply.status()));
        }
        let (send, mut digest) = oneshot::channel();
        let mut send = Some(send);
        let mut hash = Sha256::new();
        let mut sent = offset;
        let started = Instant::now();
        let stream = reply.into_body().into_data_stream();
        #[cfg(test)]
        let stream = {
            let mut budget = u64::MAX;
            if let Some(truncate) = &self.truncate {
                truncate.offsets.lock().unwrap().push(offset);
                if truncate.cut.lock().unwrap().insert(part.name.clone()) {
                    budget = (size - offset) / 2;
                }
            }
            stream
                .map_ok(move |mut chunk| {
                    let keep = budget.min(chunk.len() as u64);
                    budget -= keep;
                    chunk.truncate(keep as usize);
                    chunk
                })
                .try_filter(|chunk| ready(!chunk.is_empty()))
        };
        let stream = stream.inspect_ok(move |chunk| {
            hash.update(chunk);
            sent += chunk.len() as u64;
            let rate = (sent - offset) as f64 / started.elapsed().as_secs_f64();
            progress(sent, rate as u64);
            if sent == size
                && let Some(send) = send.take()
            {
                let _ = send.send(sha256_hex(mem::take(&mut hash)));
            }
        });
        #[cfg(test)]
        let stream = {
            let pause = self.pause_send.clone();
            let cancelled = cancel.clone();
            stream.then(move |chunk| {
                let pause = pause.clone();
                let cancelled = cancelled.clone();
                async move {
                    if let Some(ready) = pause {
                        ready.notify_one();
                        cancelled.cancelled().await;
                    }
                    chunk
                }
            })
        };
        let request = Request::put(format!("{import}/parts/{}", part.name))
            .extension(self.caller.clone())
            .header(CONTENT_RANGE, range)
            .header(CONTENT_LENGTH, size - offset)
            .body(Body::from_stream(
                stream.take_until(cancel.cancelled_owned()),
            ))?;
        let received = self.received(self.target.http(request).await, part).await;
        let actual = digest.try_recv().map_err(|_| RelayError::Incomplete)?;
        if received? != size {
            return Err(RelayError::Incomplete);
        }
        if offset == 0 && actual != part.sha256 {
            return Err(RelayError::Changed);
        }
        Ok(())
    }
}
